- Internal: a compute's engine knows a second group, for statements that may write, and takes the workspace's
  catalogs as writable. No statement uses the group yet: every statement still only reads.
- Upgrade: a compute that was running before the upgrade does not know the new group until it is started again.
