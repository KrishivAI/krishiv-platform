- Added: old snapshots of managed tables are removed by the settings under **Automatic cleanup** of a table's **Health**
  tab. What time travel, a tag, a branch, a stream, a materialized view or a pipeline needs stays. No data file is deleted
  yet.
- Changed: a commit that removes a snapshot a stream finds its place by, or any snapshot while the workspace has a
  materialized view or a pipeline, is refused with `KRISHIV_SNAPSHOT_PINNED_BY_STREAM` or
  `KRISHIV_SNAPSHOT_PINNED_BY_VIEW`.
- Changed: when the grace period of a deleted workspace ends, the files of its managed tables and volumes, its saved
  notebook outputs and its pipelines' state are deleted too. A legal hold keeps them, and the trash's safety stop
  covers them.
- Upgrade: deleted workspaces past their grace period lose their files after the upgrade, also those an earlier version
  purged and whose files it left. Snapshots older than 7 days are removed from managed tables unless their settings say
  otherwise. Change the settings or make a backup first if you need them.
