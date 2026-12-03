# Agent runtime

Trader and router slots run inside the Rust engine. Configure the model and provider in Settings → Providers; no separate daemon or Node installation is required.

The runtime streams model turns, executes registered tools, and accepts a structured decision through `submit_decision` or a matching JSON response. Eval runs in record mode persist trajectory frames. Replay reads those frames without contacting the model provider.

For the standalone MCP server used by external clients, see [MCP surface](/docs?slug=mcp).
