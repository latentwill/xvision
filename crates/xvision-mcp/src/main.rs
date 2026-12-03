//! `xvn-mcp` / `xvision-mcp` — Model Context Protocol server (stdio transport).
//!
//! An MCP host launches this process. Protocol messages use stdin/stdout;
//! logs use stderr.

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    xvision_mcp::run_stdio_server().await
}
