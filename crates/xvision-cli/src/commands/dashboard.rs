//! `xvn dashboard serve` — boot the embedded SPA + axum API on localhost.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, Subcommand};

#[derive(Args, Debug)]
pub struct DashboardCmd {
    #[command(subcommand)]
    pub op: Op,
}

#[derive(Subcommand, Debug)]
pub enum Op {
    /// Start the dashboard HTTP server (embedded SPA + /api/*).
    Serve(ServeArgs),
}

#[derive(Args, Debug)]
pub struct ServeArgs {
    /// Bind address. Defaults to localhost:8788.
    #[arg(long, default_value = "127.0.0.1:8788")]
    pub bind: String,
    /// Override the XVN home dir (defaults to $XVN_HOME or ~/.xvn).
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Unix socket path for the autooptimizer IPC bridge (AR-3).
    ///
    /// When set, the dashboard listens on this socket for newline-delimited
    /// JSON `CycleProgressEvent` messages from `xvn optimize run --ipc-socket
    /// <path>` and streams them to connected browser clients via
    /// `GET /api/autooptimizer/events` (SSE).
    ///
    /// Example: --autooptimizer-ipc-socket /tmp/xvn-events.sock
    #[arg(long)]
    pub autooptimizer_ipc_socket: Option<PathBuf>,
}

pub async fn run(cmd: DashboardCmd) -> anyhow::Result<()> {
    match cmd.op {
        Op::Serve(args) => {
            let addr: SocketAddr = args
                .bind
                .parse()
                .with_context(|| format!("invalid --bind address: {}", args.bind))?;
            let home = crate::commands::home::resolve_xvn_home(args.home)?;
            let phase = std::time::Instant::now();
            let state = xvision_dashboard::AppState::new(home).await?;
            eprintln!(
                "[startup] db_open complete ({}ms)",
                phase.elapsed().as_millis()
            );
            xvision_dashboard::serve(addr, state, args.autooptimizer_ipc_socket).await
        }
    }
}
