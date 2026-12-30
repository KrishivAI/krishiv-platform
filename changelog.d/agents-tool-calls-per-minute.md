- Changed: the platform MCP holds an agent to its `tool_calls_per_minute` (60 unless set) and a person to the
  workspace's `person_tool_calls_per_minute` (120), counted on each replica; a call over it is refused with
  `KRISHIV_AGENT_LIMIT_EXCEEDED` and `retry_after_seconds`.
