- Added: the purge of the trash deletes the files of a dropped managed table or volume, from the managed storage root
  (a folder or a place in the object store) and from the install's object store, and then its row; until now such an
  object stayed in the trash past its time. Files that cannot be deleted keep the object there: `platformd` logs
  `trash_purge_files` with the reason and tries again at the next run. The files of an external table or volume are
  never deleted.
- Added: housekeeping's `storage.temporary_files` removes, every 6 hours, the temporary files older than a day that
  stopped copies left in the managed storage root.
- Added: `platformd purge held` shows what the purge's safety stop holds (more than 50 dropped tables and volumes, or
  more than 5 TB, due at once in the install), and `platformd purge release <time>` lets the purge delete them. The
  stop no longer keeps views, functions, metric views and requested purges from being purged.
- Upgrade: the first purge after the upgrade deletes the managed tables and volumes whose time in the trash ended
  before it, with their files; they could not be restored any more.
  When they are more than the safety stop allows, they wait for `platformd purge release`.
- Changed: a file in the object store under a name `platformd` cannot delete (longer than 512 bytes, with an empty,
  `.` or `..` part, a backslash or a control character) no longer keeps the other files of its dropped table or
  volume, unless the store lists a full page (1,000) of such files before them. The row stays in the trash until
  someone removes the file. Tables made below an earlier managed storage root stay in the trash too.
