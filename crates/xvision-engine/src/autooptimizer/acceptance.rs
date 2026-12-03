use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{sqlite::SqliteRow, Row, SqlitePool};
use std::path::Path;

use crate::autooptimizer::blob_store::BlobStore;
use crate::autooptimizer::content_hash::ContentHash;
use crate::autooptimizer::gate::GateVerdict;
use crate::autooptimizer::lineage::{LineageStatus, LineageStore};
use crate::strategies::store::{strategy_store_dir, FilesystemStore, StrategyStore};
use crate::strategies::Strategy;

#[derive(Debug, Clone, Default)]
pub struct AcceptStrategyOptions {
    pub strategy_id: Option<String>,
    pub display_name: Option<String>,
    pub accepted_by: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AcceptStrategyError {
    #[error("optimizer candidate {hash} not found in lineage")]
    CandidateNotFound { hash: String },
    #[error("only active optimizer candidates can be accepted ({hash} is {status})")]
    InactiveCandidate { hash: String, status: String },
    #[error("only passing optimizer candidates can be accepted ({hash} gate verdict is {verdict})")]
    NonPassingCandidate { hash: String, verdict: String },
    #[error("optimizer candidate blob {hash} not found")]
    BlobNotFound {
        hash: String,
        #[source]
        source: anyhow::Error,
    },
    #[error("optimizer candidate {hash} is not a strategy: {source}")]
    InvalidStrategy {
        hash: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid strategy id {strategy_id}: {source}")]
    InvalidStrategyId {
        strategy_id: String,
        #[source]
        source: crate::strategies::id::StrategyIdError,
    },
    #[error("strategy id {strategy_id} already exists; choose a different --strategy-id")]
    StrategyAlreadyExists { strategy_id: String },
    #[error("strategy id {strategy_id} is already linked to an accepted optimizer candidate")]
    StrategyAlreadyLinked { strategy_id: String },
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl AcceptStrategyError {
    fn internal(error: impl Into<anyhow::Error>) -> Self {
        Self::Internal(error.into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AcceptedStrategy {
    pub strategy_id: String,
    pub source_bundle_hash: String,
    pub promoted_strategy_hash: String,
    pub parent_bundle_hash: Option<String>,
    pub root_bundle_hash: Option<String>,
    pub cycle_id: Option<String>,
    pub accepted_by: Option<String>,
    pub accepted_at: DateTime<Utc>,
}

pub async fn ensure_acceptance_schema(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS autooptimizer_strategy_acceptances (
            source_bundle_hash TEXT PRIMARY KEY NOT NULL,
            strategy_id TEXT NOT NULL UNIQUE,
            promoted_strategy_hash TEXT NOT NULL,
            parent_bundle_hash TEXT,
            root_bundle_hash TEXT,
            cycle_id TEXT,
            accepted_by TEXT,
            accepted_at TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )"#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_autooptimizer_strategy_acceptances_strategy_id \
         ON autooptimizer_strategy_acceptances(strategy_id)",
    )
    .execute(pool)
    .await?;

    Ok(())
}

pub async fn load_acceptance_by_strategy_id(
    pool: &SqlitePool,
    strategy_id: &str,
) -> Result<Option<AcceptedStrategy>> {
    ensure_acceptance_schema(pool).await?;
    let row = sqlx::query(
        r#"SELECT strategy_id, source_bundle_hash, promoted_strategy_hash, parent_bundle_hash,
                  root_bundle_hash, cycle_id, accepted_by, accepted_at
           FROM autooptimizer_strategy_acceptances
           WHERE strategy_id = ?"#,
    )
    .bind(strategy_id)
    .fetch_optional(pool)
    .await?;

    row.map(row_to_accepted_strategy).transpose()
}

pub async fn load_acceptance_by_source_hash(
    pool: &SqlitePool,
    source_hash: &ContentHash,
) -> Result<Option<AcceptedStrategy>> {
    ensure_acceptance_schema(pool).await?;
    let row = sqlx::query(
        r#"SELECT strategy_id, source_bundle_hash, promoted_strategy_hash, parent_bundle_hash,
                  root_bundle_hash, cycle_id, accepted_by, accepted_at
           FROM autooptimizer_strategy_acceptances
           WHERE source_bundle_hash = ?"#,
    )
    .bind(source_hash.to_hex())
    .fetch_optional(pool)
    .await?;

    row.map(row_to_accepted_strategy).transpose()
}

pub async fn accept_strategy_candidate(
    pool: &SqlitePool,
    xvn_home: &Path,
    source_hash: ContentHash,
    options: AcceptStrategyOptions,
) -> std::result::Result<AcceptedStrategy, AcceptStrategyError> {
    ensure_acceptance_schema(pool)
        .await
        .map_err(AcceptStrategyError::internal)?;

    let source_hex = source_hash.to_hex();
    let lineage = LineageStore::new(pool.clone());
    let node = lineage
        .get(&source_hash)
        .await
        .map_err(AcceptStrategyError::internal)?
        .ok_or_else(|| AcceptStrategyError::CandidateNotFound {
            hash: source_hex.clone(),
        })?;

    if node.status != LineageStatus::Active {
        return Err(AcceptStrategyError::InactiveCandidate {
            hash: source_hex.clone(),
            status: node.status.as_str().to_string(),
        });
    }

    if node.gate_verdict != GateVerdict::Pass {
        return Err(AcceptStrategyError::NonPassingCandidate {
            hash: source_hex.clone(),
            verdict: gate_verdict_label(&node.gate_verdict).to_string(),
        });
    }

    if let Some(existing) = load_acceptance_by_source_hash(pool, &source_hash)
        .await
        .map_err(AcceptStrategyError::internal)?
    {
        return Ok(existing);
    }

    let blobs = BlobStore::new(xvn_home.join("lineage").join("blobs"));
    let candidate_json = blobs
        .get_json(&source_hash)
        .await
        .map_err(|source| AcceptStrategyError::BlobNotFound {
            hash: source_hex.clone(),
            source,
        })?;
    let mut strategy: Strategy =
        serde_json::from_value(candidate_json).map_err(|source| AcceptStrategyError::InvalidStrategy {
            hash: source_hex.clone(),
            source,
        })?;

    let accepted_at = Utc::now();
    let strategy_id = options
        .strategy_id
        .unwrap_or_else(|| format!("opt-{}", &source_hex[..12]));
    strategy.manifest.id = strategy_id.clone();
    strategy.manifest.display_name = options
        .display_name
        .unwrap_or_else(|| format!("optimizer-candidate-{}", &source_hex[..8]));

    let parent_bundle_hash = node.parent_hash.map(|h| h.to_hex());
    let root_bundle_hash = resolve_root_bundle_hash(&lineage, source_hash)
        .await
        .map_err(AcceptStrategyError::internal)?;

    let promoted_json =
        serde_json::to_value(&strategy).map_err(|e| AcceptStrategyError::internal(anyhow!(e)))?;
    let promoted_strategy_hash = ContentHash::of_json(&promoted_json).to_hex();

    let store = FilesystemStore::new(strategy_store_dir(xvn_home));
    let strategy_path =
        store
            .path_for(&strategy_id)
            .map_err(|source| AcceptStrategyError::InvalidStrategyId {
                strategy_id: strategy_id.clone(),
                source,
            })?;
    if tokio::fs::try_exists(&strategy_path)
        .await
        .map_err(|e| AcceptStrategyError::internal(anyhow!(e)))?
    {
        return Err(AcceptStrategyError::StrategyAlreadyExists { strategy_id });
    }
    if load_acceptance_by_strategy_id(pool, &strategy_id)
        .await
        .map_err(AcceptStrategyError::internal)?
        .is_some()
    {
        return Err(AcceptStrategyError::StrategyAlreadyLinked { strategy_id });
    }

    store.save(&strategy).await.map_err(|e| {
        AcceptStrategyError::internal(anyhow!(
            "save accepted optimizer candidate {} as strategy {}: {e}",
            source_hex,
            strategy_id
        ))
    })?;

    sqlx::query(
        r#"INSERT INTO autooptimizer_strategy_acceptances (
            source_bundle_hash, strategy_id, promoted_strategy_hash, parent_bundle_hash,
            root_bundle_hash, cycle_id, accepted_by, accepted_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(&source_hex)
    .bind(&strategy_id)
    .bind(&promoted_strategy_hash)
    .bind(parent_bundle_hash.as_deref())
    .bind(root_bundle_hash.as_deref())
    .bind(node.cycle_id.as_deref())
    .bind(options.accepted_by.as_deref())
    .bind(accepted_at.to_rfc3339())
    .execute(pool)
    .await
    .map_err(|e| {
        AcceptStrategyError::internal(anyhow!("record accepted optimizer candidate {source_hex}: {e}"))
    })?;

    load_acceptance_by_strategy_id(pool, &strategy_id)
        .await
        .map_err(AcceptStrategyError::internal)?
        .ok_or_else(|| AcceptStrategyError::internal(anyhow!("accepted strategy {strategy_id} was not persisted")))
}

pub async fn resolve_accepted_strategy_parent(
    pool: &SqlitePool,
    strategy_id: &str,
) -> Result<Option<ContentHash>> {
    let Some(row) = load_acceptance_by_strategy_id(pool, strategy_id).await? else {
        return Ok(None);
    };
    Ok(Some(ContentHash::from_hex(&row.source_bundle_hash)?))
}

async fn resolve_root_bundle_hash(lineage: &LineageStore, hash: ContentHash) -> Result<Option<String>> {
    let mut current = hash;
    loop {
        let Some(node) = lineage.get(&current).await? else {
            return Ok(Some(current.to_hex()));
        };
        match node.parent_hash {
            Some(parent) => current = parent,
            None => return Ok(Some(current.to_hex())),
        }
    }
}

fn row_to_accepted_strategy(row: SqliteRow) -> Result<AcceptedStrategy> {
    let accepted_at_raw: String = row.try_get("accepted_at")?;
    let accepted_at = DateTime::parse_from_rfc3339(&accepted_at_raw)
        .with_context(|| format!("parse accepted_at {accepted_at_raw}"))?
        .with_timezone(&Utc);

    Ok(AcceptedStrategy {
        strategy_id: row.try_get("strategy_id")?,
        source_bundle_hash: row.try_get("source_bundle_hash")?,
        promoted_strategy_hash: row.try_get("promoted_strategy_hash")?,
        parent_bundle_hash: row.try_get("parent_bundle_hash")?,
        root_bundle_hash: row.try_get("root_bundle_hash")?,
        cycle_id: row.try_get("cycle_id")?,
        accepted_by: row.try_get("accepted_by")?,
        accepted_at,
    })
}

fn gate_verdict_label(verdict: &GateVerdict) -> &'static str {
    match verdict {
        GateVerdict::Pass => "pass",
        GateVerdict::Fail { .. } => "fail",
    }
}
