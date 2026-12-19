- Added: the install serves the platform MCP at `/w/{workspace}/mcp` and `/w/{workspace}/mcp/c/{compute}`. An MCP client
  such as Claude Code registers itself, you allow it on the console's new consent page, and it then works as you in that
  one workspace with the tools `run_query` and `server_status`. The sign-in takes the address with the workspace's name
  or id, with or without a compute. `krishiv status --json` names the address as `mcp`.
- Added: one person can have 4 `run_query` calls running at once in a workspace. One more is refused with
  `KRISHIV_AGENT_LIMIT_EXCEEDED`.
