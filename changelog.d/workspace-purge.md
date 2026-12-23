- Fixed: after the grace period, an hourly job removes the rows of a deleted workspace. A legal hold, a running
  compute or sandbox, or usage hours that are not final yet delay it. Files, the objects and notebook output records that name them, audit and usage records and the workspace's own
  entry are kept.
- Upgrade: the rows of workspaces already past their grace period are removed once the new version runs. A new
  migration adds one read permission for the role that does it.
