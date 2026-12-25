- Added: a job has an owner team (`owner_team_id`) and cost tags (`cost_tags`); each run keeps the ones its job had when
  the run was made. A member of the team or a workspace admin gives a job to a team, and only declared tag keys are set.
  The audit log shows a change of either.
- Added: the workspace settings `owner_team.default` and `owner_team.required`. With the second one on, a new job needs
  a team, from the request or from the default.
- Changed: a team that a job names, or a live workspace's default owner team, cannot be deleted; the answer says how
  many there are. The jobs of a deleted workspace hold the team until the workspace is purged, or is restored and its
  jobs get another team. The default of a deleted workspace does not hold the team: it is cleared with the team, so a
  restored workspace has no default owner team.
- Upgrade: a migration adds the owner team and the cost tags to jobs and runs. Existing jobs and runs have neither.
