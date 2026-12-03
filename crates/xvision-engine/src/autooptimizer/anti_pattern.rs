//! Anti-pattern memory: track recurring failure modes per strategy so they
//! can be surfaced as advisory mutator context without globally bricking the
//! workspace.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

/// A recurring failure pattern observed across optimizer cycles.
#[derive(Debug, Clone)]
pub struct AntiPattern {
    /// Content-hash of the finding (strategy_id + code + canonicalized summary).
    pub pattern_hash: String,
    /// Strategy ID this anti-pattern belongs to (empty = legacy global row).
    pub strategy_id: String,
    /// Human-readable description from first occurrence.
    pub description: String,
    /// Finding code (e.g. "SIMPLICITY", "REGIME_DEGRADED", "GATE_REJECT").
    pub code: String,
    /// How many cycles have produced this finding.
    pub occurrence_count: u64,
    /// When first observed.
    pub first_seen: DateTime<Utc>,
    /// When last observed.
    pub last_seen: DateTime<Utc>,
    /// Promoted to recurring advisory status (≥ 3 occurrences).
    pub auto_reject: bool,
}

/// Ensure the `autooptimizer_anti_patterns` table exists (migration 058) and
/// has the additive `strategy_id` column.
pub async fn ensure_schema(pool: &SqlitePool) -> anyhow::Result<()> {
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS autooptimizer_anti_patterns (
            pattern_hash TEXT PRIMARY KEY,
            strategy_id TEXT NOT NULL DEFAULT '',
            description TEXT NOT NULL DEFAULT '',
            code TEXT NOT NULL DEFAULT '',
            occurrence_count INTEGER NOT NULL DEFAULT 1,
            first_seen TEXT NOT NULL,
            last_seen TEXT NOT NULL,
            auto_reject INTEGER NOT NULL DEFAULT 0
        )",
    )
    .execute(pool)
    .await?;
    let has_strategy_id: bool = sqlx::query(
        "SELECT 1 FROM pragma_table_info('autooptimizer_anti_patterns') WHERE name = 'strategy_id'",
    )
    .fetch_optional(pool)
    .await?
    .is_some();
    if !has_strategy_id {
        sqlx::query(
            "ALTER TABLE autooptimizer_anti_patterns ADD COLUMN strategy_id TEXT NOT NULL DEFAULT ''",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Record a finding scoped to `strategy_id` in the anti-pattern registry.
pub async fn record_finding_for_strategy(
    pool: &SqlitePool,
    strategy_id: &str,
    code: &str,
    summary: &str,
) -> anyhow::Result<()> {
    ensure_schema(pool).await?;
    let hash = hash_finding(strategy_id, code, summary);
    let now = Utc::now().to_rfc3339();

    let existing: Option<(u64, bool)> = sqlx::query_as(
        "SELECT occurrence_count, auto_reject FROM autooptimizer_anti_patterns WHERE pattern_hash = ?",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await?
    .map(|(c, ar): (i64, bool)| (c as u64, ar));

    match existing {
        Some((count, auto_reject)) => {
            let new_count = count.saturating_add(1);
            let promote = !auto_reject && new_count >= 3;
            sqlx::query(
                "UPDATE autooptimizer_anti_patterns SET \
                 occurrence_count = ?, last_seen = ?, \
                 auto_reject = MAX(auto_reject, ?) \
                 WHERE pattern_hash = ?",
            )
            .bind(new_count as i64)
            .bind(&now)
            .bind(promote as i32)
            .bind(&hash)
            .execute(pool)
            .await?;
            if promote {
                tracing::debug!(
                    pattern_hash = %hash,
                    strategy_id,
                    code,
                    occurrences = new_count,
                    "recurring failure pattern recorded as advisory anti-pattern"
                );
            }
        }
        None => {
            sqlx::query(
                "INSERT INTO autooptimizer_anti_patterns \
                 (pattern_hash, strategy_id, description, code, occurrence_count, first_seen, last_seen, auto_reject) \
                 VALUES (?, ?, ?, ?, 1, ?, ?, 0)",
            )
            .bind(&hash)
            .bind(strategy_id)
            .bind(summary)
            .bind(code)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
    }

    Ok(())
}

/// Record a finding without an explicit strategy id (back-compat helper).
pub async fn record_finding(pool: &SqlitePool, code: &str, summary: &str) -> anyhow::Result<()> {
    record_finding_for_strategy(pool, "", code, summary).await
}

/// Query all anti-patterns that have been promoted to `auto_reject`.
pub async fn load_auto_reject_patterns(pool: &SqlitePool) -> anyhow::Result<Vec<AntiPattern>> {
    ensure_schema(pool).await?;
    let rows = sqlx::query_as::<_, (String, String, String, String, i64, String, String, bool)>(
        "SELECT pattern_hash, strategy_id, description, code, occurrence_count, \
         first_seen, last_seen, auto_reject \
         FROM autooptimizer_anti_patterns WHERE auto_reject = 1 \
         ORDER BY occurrence_count DESC",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows_to_anti_patterns(rows))
}

/// Load recurring failure patterns scoped to `strategy_id` for mutator advisory context.
pub async fn load_advisory_anti_patterns(
    pool: &SqlitePool,
    strategy_id: &str,
    limit: usize,
) -> anyhow::Result<Vec<AntiPattern>> {
    ensure_schema(pool).await?;
    let rows = sqlx::query_as::<_, (String, String, String, String, i64, String, String, bool)>(
        "SELECT pattern_hash, strategy_id, description, code, occurrence_count, \
         first_seen, last_seen, auto_reject \
         FROM autooptimizer_anti_patterns \
         WHERE strategy_id = ? \
         ORDER BY occurrence_count DESC, last_seen DESC \
         LIMIT ?",
    )
    .bind(strategy_id)
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;

    Ok(rows_to_anti_patterns(rows))
}

fn rows_to_anti_patterns(
    rows: Vec<(String, String, String, String, i64, String, String, bool)>,
) -> Vec<AntiPattern> {
    rows.into_iter()
        .map(|(h, strategy_id, desc, code, cnt, fs, ls, ar)| AntiPattern {
            pattern_hash: h,
            strategy_id,
            description: desc,
            code,
            occurrence_count: cnt as u64,
            first_seen: DateTime::parse_from_rfc3339(&fs)
                .unwrap_or_default()
                .with_timezone(&Utc),
            last_seen: DateTime::parse_from_rfc3339(&ls)
                .unwrap_or_default()
                .with_timezone(&Utc),
            auto_reject: ar,
        })
        .collect()
}

/// Deterministic SHA-256 content hash over strategy_id + code + canonicalized summary.
fn hash_finding(strategy_id: &str, code: &str, summary: &str) -> String {
    let canonical = summary
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut hasher = Sha256::new();
    hasher.update(strategy_id.as_bytes());
    hasher.update(b"\x00");
    hasher.update(code.as_bytes());
    hasher.update(b"\x00");
    hasher.update(canonical.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect(":memory:").await.unwrap();
        ensure_schema(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn first_occurrence_inserts() {
        let pool = test_pool().await;
        record_finding(&pool, "TEST", "something broke").await.unwrap();
        let all = load_auto_reject_patterns(&pool).await.unwrap();
        assert!(all.is_empty(), "first occurrence not promoted");
    }

    #[tokio::test]
    async fn third_occurrence_promotes_and_scopes_by_strategy() {
        let pool = test_pool().await;
        for _ in 0..3 {
            record_finding_for_strategy(&pool, "strat-a", "SIMPLICITY", "parameter explosion")
                .await
                .unwrap();
        }
        let all = load_auto_reject_patterns(&pool).await.unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].auto_reject);
        assert_eq!(all[0].occurrence_count, 3);
        assert_eq!(all[0].strategy_id, "strat-a");

        let adv_a = load_advisory_anti_patterns(&pool, "strat-a", 10).await.unwrap();
        assert_eq!(adv_a.len(), 1);
        let adv_b = load_advisory_anti_patterns(&pool, "strat-b", 10).await.unwrap();
        assert!(adv_b.is_empty());
    }

    #[tokio::test]
    async fn hash_is_stable_for_same_input() {
        let h1 = hash_finding("strat-a", "SIMPLICITY", "parameter explosion");
        let h2 = hash_finding("strat-a", "SIMPLICITY", "parameter  explosion");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 64);
    }
}
