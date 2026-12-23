- Added: each tool call through the platform MCP is written to `agent_activity`. Calls wait in a spool folder
  (`KRISHIV_MCP_SPOOL_DIR`; unset, none is recorded) and reach the table within seconds; a workspace whose spool
  is full has its calls refused until it drains.
