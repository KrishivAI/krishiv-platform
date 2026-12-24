- Internal: a workspace admin can set an agent's limits (`/api/v1/w/{ws}/agents/{agent}/limits`) and the workspace's
  default limits and MCP settings (`/api/v1/w/{ws}/settings/agents`). An answer shows the numbers in force and the
  computes that do not hold the agent to them yet. The numbers are kept; enforcing them follows.
