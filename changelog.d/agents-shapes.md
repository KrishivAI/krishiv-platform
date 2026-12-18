- Internal: the agents module starts: the tables, routes, limits and proposal states of agents as principals. Nothing
  serves them yet.
- Upgrade: a new migration adds the agents tables and columns on `workspace_agent_settings`; no existing row changes
  its meaning.
