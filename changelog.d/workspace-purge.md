- Fixed: after the grace period, an hourly job removes the rows of a deleted workspace. A legal hold or a running
  compute or sandbox delays it. Files, the objects that hold them, audit and usage records and the workspace's own
  entry are kept.
- Upgrade: the rows of workspaces already past their grace period are removed once the new version runs. A new
  migration adds one read permission for the role that does it.
