//! Explicit opt-in only: trades 0.001 BTC on an initially flat, funded testnet wallet.
use xvision_execution::aster::ASTER_TESTNET_BASE;
use xvision_execution::{AsterSurface, BrokerOrderRequest, BrokerSurface, Side};

#[tokio::test]
#[ignore = "live Aster testnet; needs a funded isolated wallet and ASTER_API_KEY / ASTER_ACCOUNT_ADDRESS"]
async fn aster_testnet_smoke() -> anyhow::Result<()> {
    let network = std::env::var("ASTER_NETWORK").unwrap_or_else(|_| "testnet".into());
    let base = std::env::var("ASTER_BASE_URL").unwrap_or_else(|_| ASTER_TESTNET_BASE.into());
    anyhow::ensure!(
        network.eq_ignore_ascii_case("testnet") && base.trim_end_matches('/') == ASTER_TESTNET_BASE,
        "smoke refuses to trade outside the official testnet"
    );
    let surface = AsterSurface::from_credentials(
        &std::env::var("ASTER_API_KEY")?,
        &std::env::var("ASTER_ACCOUNT_ADDRESS")?,
        &network,
        Some(&base),
    )?;
    anyhow::ensure!(surface.balance().await? > 0.0, "fund testnet wallet first");
    anyhow::ensure!(
        surface.position("BTC").await? == 0.0,
        "requires a flat BTC position"
    );
    let run = uuid::Uuid::new_v4().simple().to_string();
    let open = BrokerOrderRequest {
        asset: "BTC".into(),
        side: Side::Buy,
        size: 0.001,
        reference_price_usd: 100_000.0,
        stop_loss_pct: None,
        take_profit_pct: None,
        idempotency_key: format!("{run}-o"),
        execution_hint: None,
    };
    let fill = surface.submit_order(open.clone()).await?;
    let close = BrokerOrderRequest {
        side: Side::Sell,
        size: fill.fill_size,
        reference_price_usd: fill.fill_price.unwrap_or(open.reference_price_usd),
        idempotency_key: format!("{run}-c"),
        execution_hint: None,
        ..open
    };
    let closed = surface.submit_order(close).await?;
    anyhow::ensure!(
        closed.fill_size == fill.fill_size && surface.position("BTC").await? == 0.0,
        "testnet position not flat after close"
    );
    Ok(())
}
