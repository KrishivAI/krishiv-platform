- Internal: an organization admin can make agents, each owned by a person or a team, change who owns one and delete it;
  the owner can change what it is for and give it up to two credentials (`/api/v1/org/agents`). A workspace admin admits
  an agent to a workspace as a viewer and removes it (`/api/v1/w/{ws}/agents`); the role-binding routes refuse an
  agent. Another owner ends the agent's credentials and tokens. An agent cannot sign in yet.
- Internal: a team that owns an agent is not deleted; the answer names the agents as what must be moved first. An
  agent deleted while the team owned it counts too.
