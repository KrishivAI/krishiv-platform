- Upgrade: a migration adds the table `lineage_views` and database triggers that mark a view for analysis when it, or a
  name that it reads, changes. Views that exist at the upgrade are marked for analysis.
- Internal: the rows of `system.lineage.tables` for workspace admins (LI-1d). SQL cannot read the table yet.
- Internal: what a view reads is recorded when the view changes (LI-1e). The plan comes from a compute that is already
  running and that the view's owner may use; none is started for it.
