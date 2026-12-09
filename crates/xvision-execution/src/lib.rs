//! xvision-execution — Stage 3 executors.
//!
//! Phase 6.1 ships the `Executor` trait + `ExecutionReceipt` / `ExecutorError`.
//! Phase 6.2 wires `AlpacaExecutor`. Phase 6.3 (sequenced post Phase 8 per
//! `v1-build-steps.md`) wires `OrderlyExecutor`. Phase 6.4's backtest sim
//! lives in `xvision-eval` and implements this same trait.

pub mod alpaca;
pub mod aster;
pub mod broker_surface;
pub mod bybit;
pub mod byreal;
pub mod byreal_clmm;
pub mod byreal_spot;
pub mod executor;
pub mod hyperliquid;
pub mod orderly;
pub mod virtuals;

pub use alpaca::AlpacaExecutor;
pub use aster::{
    aster_symbol_for, AsterAccountSummary, AsterApi, AsterOrderReq, AsterOrderResp, AsterPosition,
    AsterPositionMode, AsterSurface, MockAsterApi, ReqwestAsterApi,
};
pub use broker_surface::{
    AlpacaLiveSurface, AlpacaPaperSurface, BrokerKind, BrokerOrderKind, BrokerSurface,
    MockBrokerSurface, OrderConfirmation, OrderExecutionHint, OrderRequest as BrokerOrderRequest,
    OrderlyLiveSurface, Side,
};
pub use bybit::{BybitPaperSurface, BybitTestnetClient, MockBybitClient};
pub use byreal::{
    ByrealLiveSurface, ByrealPerpsApi, ByrealPerpsExecutor, ByrealPosition, ByrealSide, SubprocessByrealApi,
};
pub use byreal_spot::{
    ByrealSpotApi, ByrealSpotMode, ByrealSpotSurface, SubprocessByrealSpotApi, SwapResult,
};
pub use executor::{ExecutionReceipt, Executor, ExecutorError};
pub use hyperliquid::HyperliquidSurface;
pub use orderly::{OrderlyExecutor, OrderlyPosition, VenueSnapshot};
pub use virtuals::{
    DegenArenaSurface, HlOrderAck, HlOrderReq, HlPosition, HyperliquidApi, MockHyperliquidApi,
    ReqwestHyperliquidApi,
};
