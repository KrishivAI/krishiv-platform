- Added: the workspace setting `mcp_data_tools` applies to platform MCP callers: `metadata_only` serves no
  tool that returns table data and `off` serves no data tool. A refused call answers `KRISHIV_MCP_TOOL_DISABLED`.
  Unless the value is `on`, the SQL of a verified query is answered with its literals hidden.
