- Internal: an agent's owner or an organization admin can suspend it, which ends its tokens, and resume it
  (`/api/v1/org/agents/{agent}:suspend`, `:resume`). What an admin suspended, only an admin resumes. An agent is also
  suspended when its owner is deactivated or its team has no active person left, until it has an owner again. Its
  open engine sessions end within 30 seconds; a removed agent's limits, and a deleted agent's rows, go once its last
  token has expired. New metric `krishiv_platform_agents_sessions_ended_after_suspend_total`.
