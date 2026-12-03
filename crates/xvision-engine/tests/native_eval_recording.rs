//! Recording configuration and schema provisioned by the eval API.
use tempfile::TempDir;

#[tokio::test]
async fn api_context_open_provisions_trajectory_tables() {
    use xvision_engine::api::{Actor, ApiContext};

    let dir = TempDir::new().unwrap();
    let ctx = ApiContext::open(dir.path(), Actor::Cli { user: "test".into() })
        .await
        .expect("open ApiContext");

    for table in ["trajectory_recordings", "trajectory_frames"] {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?")
                .bind(table)
                .fetch_one(&ctx.db)
                .await
                .expect("query sqlite_master");
        assert_eq!(
            count, 1,
            "main migrator (migration 040) must provision the `{table}` table"
        );
    }
}

/// §2-D: recording is driven by the per-run `trajectory_mode` config (the
/// operator's chosen knob), NOT the removed `XVN_TRAJECTORY_RECORD` env var.
/// The eval gate (`api::eval::run_inner`) mints a `recording_request` iff
/// `req.trajectory_mode.records()`; `Record` records, `Live` (the default)
/// does not. This locks the config→record mapping that the integration flow
/// above exercises at the executor level (`TrajectoryMode::Record`).
#[test]
fn recording_mode_gate_is_config_driven() {
    use xvision_engine::api::eval::RunTrajectoryMode;

    assert!(
        RunTrajectoryMode::Record.records(),
        "Record mode mints a recording"
    );
    assert!(
        !RunTrajectoryMode::Live.records(),
        "Live mode records nothing (byte-identical to a non-recorded run)"
    );
    assert!(
        !RunTrajectoryMode::default().records(),
        "default is Live — recording is opt-in, preserving non-record byte-identity"
    );
}
