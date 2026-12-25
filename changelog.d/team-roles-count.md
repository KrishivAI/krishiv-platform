- Fixed: what a team is in a workspace now counts for the people and service principals in it, everywhere. A role given
  to the team is theirs; they got `404` until they were added to the workspace themselves. A team that is a member
  without a role lets its people enter the workspace and nothing more. Being in a member team is also enough for
  something to run as a person, to sign in to the workspace over MCP and to own a webhook. A deactivated team gives
  no access, and an agent still gets none through a team. A person who has a role but is a member neither
  themselves nor through a team no longer sees the workspace, as every other access check already had it.
