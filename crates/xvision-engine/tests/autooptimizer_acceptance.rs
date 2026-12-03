use chrono::Utc;
use sqlx::sqlite::SqlitePoolOptions;
use tempfile::TempDir;
use xvision_engine::autooptimizer::acceptance::{
    accept_strategy_candidate, ensure_acceptance_schema, load_acceptance_by_strategy_id,
    resolve_accepted_strategy_parent, AcceptStrategyOptions,
};
use xvision_engine::autooptimizer::blob_store::BlobStore;
use xvision_engine::autooptimizer::gate::GateVerdict;
use xvision_engine::autooptimizer::lineage::{
    ensure_lineage_schema, LineageNode, LineageStatus, LineageStore,
};
use xvision_engine::strategies::risk::RiskPreset;
use xvision_engine::strategies::store::{strategy_store_dir, FilesystemStore, StrategyStore};
use xvision_engine::strategies::Strategy;

async fn fresh_pool() -> sqlx::SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("open sqlite");
    ensure_lineage_schema(&pool).await.expect("lineage schema");
    ensure_acceptance_schema(&pool).await.expect("acceptance schema");
    pool
}

fn sample_strategy(id: &str) -> Strategy {
    serde_json::from_value(serde_json::json!({
        "manifest": {
            "id": id,
            "display_name": "Seed Strategy",
            "plain_summary": "Trades controlled optimizer fixtures.",
            "creator": "@test",
            "template": "custom",
            "regime_fit": [],
            "asset_universe": ["BTC/USD"],
            "decision_cadence_minutes": 60,
            "attested_with": [],
            "required_tools": [],
            "risk_preset_or_config": "balanced"
        },
        "risk": RiskPreset::Balanced.expand()
    }))
    .expect("sample strategy parses")
}

async fn seed_candidate(
    pool: &sqlx::SqlitePool,
    xvn_home: &std::path::Path,
    status: LineageStatus,
) -> xvision_engine::autooptimizer::content_hash::ContentHash {
    let blobs = BlobStore::new(xvn_home.join("lineage").join("blobs"));
    let strategy = sample_strategy("seed-strategy");
    let json = serde_json::to_value(&strategy).expect("strategy json");
    let hash = blobs.put_json(&json).await.expect("write blob");
    LineageStore::new(pool.clone())
        .insert(&LineageNode {
            bundle_hash: hash,
            parent_hash: None,
            gate_verdict: GateVerdict::Pass,
            status,
            cycle_id: Some("cycle-1".into()),
            created_at: Utc::now(),
            diversity_score: None,
            mutation_diff_json: None,
            seed: None,
            data_window_json: None,
            objective: None,
        })
        .await
        .expect("insert lineage node");
    hash
}

#[tokio::test]
async fn accepting_active_candidate_creates_strategy_file_and_ledger_provenance() {
    let pool = fresh_pool().await;
    let tmp = TempDir::new().unwrap();
    let hash = seed_candidate(&pool, tmp.path(), LineageStatus::Active).await;

    let accepted = accept_strategy_candidate(
        &pool,
        tmp.path(),
        hash,
        AcceptStrategyOptions {
            accepted_by: Some("operator@test".into()),
            ..Default::default()
        },
    )
    .await
    .expect("active candidate accepted");

    assert_eq!(accepted.source_bundle_hash, hash.to_hex());
    assert!(accepted.strategy_id.starts_with("opt-"));
    assert_eq!(accepted.parent_bundle_hash, None);
    assert_eq!(accepted.cycle_id.as_deref(), Some("cycle-1"));

    let store = FilesystemStore::new(strategy_store_dir(tmp.path()));
    let promoted = store
        .load(&accepted.strategy_id)
        .await
        .expect("promoted strategy loads");
    assert_eq!(promoted.manifest.id, accepted.strategy_id);
    assert_eq!(
        promoted.manifest.display_name,
        format!("optimizer-candidate-{}", &hash.to_hex()[..8])
    );

    let row = load_acceptance_by_strategy_id(&pool, &accepted.strategy_id)
        .await
        .expect("lookup succeeds")
        .expect("acceptance row exists");
    assert_eq!(row.source_bundle_hash, hash.to_hex());
    assert_eq!(row.strategy_id, accepted.strategy_id);
    assert_eq!(row.accepted_by.as_deref(), Some("operator@test"));

    let resolved = resolve_accepted_strategy_parent(&pool, &accepted.strategy_id)
        .await
        .expect("resolve accepted parent")
        .expect("resolved hash");
    assert_eq!(resolved, hash);
}

#[tokio::test]
async fn accepting_same_candidate_is_idempotent() {
    let pool = fresh_pool().await;
    let tmp = TempDir::new().unwrap();
    let hash = seed_candidate(&pool, tmp.path(), LineageStatus::Active).await;

    let first = accept_strategy_candidate(&pool, tmp.path(), hash, AcceptStrategyOptions::default())
        .await
        .expect("first accept");
    let second = accept_strategy_candidate(&pool, tmp.path(), hash, AcceptStrategyOptions::default())
        .await
        .expect("second accept");

    assert_eq!(second.strategy_id, first.strategy_id);
    assert_eq!(second.promoted_strategy_hash, first.promoted_strategy_hash);

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM autooptimizer_strategy_acceptances")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1, "repeat accept must not duplicate records");
}

#[tokio::test]
async fn repeat_accept_revalidates_source_status_before_returning_existing_row() {
    let pool = fresh_pool().await;
    let tmp = TempDir::new().unwrap();
    let hash = seed_candidate(&pool, tmp.path(), LineageStatus::Active).await;

    accept_strategy_candidate(&pool, tmp.path(), hash, AcceptStrategyOptions::default())
        .await
        .expect("first accept");
    LineageStore::new(pool.clone())
        .set_status(&hash, LineageStatus::Rejected)
        .await
        .expect("retire accepted source");

    let err = accept_strategy_candidate(&pool, tmp.path(), hash, AcceptStrategyOptions::default())
        .await
        .expect_err("accepted row must not bypass current source status");

    assert!(
        err.to_string()
            .contains("only active optimizer candidates can be accepted"),
        "unexpected error: {err:#}"
    );
}

#[tokio::test]
async fn accepting_with_existing_strategy_id_does_not_overwrite_strategy_file() {
    let pool = fresh_pool().await;
    let tmp = TempDir::new().unwrap();
    let hash = seed_candidate(&pool, tmp.path(), LineageStatus::Active).await;
    let store = FilesystemStore::new(strategy_store_dir(tmp.path()));
    let existing = sample_strategy("existing-strategy");
    store.save(&existing).await.expect("seed existing strategy");

    let err = accept_strategy_candidate(
        &pool,
        tmp.path(),
        hash,
        AcceptStrategyOptions {
            strategy_id: Some("existing-strategy".into()),
            ..Default::default()
        },
    )
    .await
    .expect_err("accepting over an existing strategy id is rejected");

    assert!(
        err.to_string()
            .contains("strategy id existing-strategy already exists"),
        "unexpected error: {err:#}"
    );
    let reloaded = store
        .load("existing-strategy")
        .await
        .expect("existing strategy still loads");
    assert_eq!(reloaded.manifest.display_name, "Seed Strategy");
}

#[tokio::test]
async fn suspect_candidate_is_rejected_by_default() {
    let pool = fresh_pool().await;
    let tmp = TempDir::new().unwrap();
    let hash = seed_candidate(&pool, tmp.path(), LineageStatus::Quarantined).await;

    let err = accept_strategy_candidate(&pool, tmp.path(), hash, AcceptStrategyOptions::default())
        .await
        .expect_err("suspect candidate cannot be accepted by default");

    assert!(
        err.to_string()
            .contains("only active optimizer candidates can be accepted"),
        "unexpected error: {err:#}"
    );
}
