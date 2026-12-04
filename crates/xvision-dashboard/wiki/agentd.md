# Agent runtime

Trader and router slots run inside the Rust engine using `genai`. Configure the model and provider in Settings → Providers; no separate agent daemon, socket, port, or Node installation is required for agent execution. Node is still used to build the dashboard frontend and by optional `npx` broker adapters; the deploy image includes it for those adapters.

The runtime streams model turns, executes registered tools, and accepts a structured decision through `submit_decision` or a matching JSON response. Eval runs in record mode persist trajectory frames. Replay reads those frames without contacting the model provider.

`config/default.toml` selects `agent_runtime = "native"`. When a slot does not set an input-token limit, `XVN_MAX_INPUT_TOKENS` sets the cumulative input-token budget (default: 1,000,000). The older `XVN_CLINE_MAX_INPUT_TOKENS` name is still accepted as a lower-priority compatibility fallback; use the native name for new configuration.

The `agentd` documentation URL is retained for existing links; it does not name a service that needs to be started.

For the standalone MCP server used by external clients, see [MCP surface](/docs?slug=mcp).
