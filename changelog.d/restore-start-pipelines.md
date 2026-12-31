- Added: `krishiv-host restore pipelines` lists the pipelines that start no run since a restore, and
  `krishiv-host restore start-pipelines <pipeline id>|--all --old-runs-stopped` lets them start again. Only the
  administrator of the machine can run it, after making sure that no run from before the restore still writes. It is
  refused while the install is held or a known run may be alive, and each start is in the audit log. See
  `docs/operations/backup-and-restore.md`.
- Fixed: when the object of a stopped compute member could not be deleted and later was not there any more, the
  sweep never said so. It does now, within five minutes, so that the pipelines of that compute can start again.
