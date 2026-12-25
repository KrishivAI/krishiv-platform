- Added: `platformd backup-worker` backs up the platform's database, with the keys `platformd backup init` makes. Backups
  are encrypted and signed; only the kit opens them, so keep it off the machine. The compose install does not run the
  worker yet, and this release has no command that restores a backup.
- Added: API routes for an organization's admin: read and change the backup schedule
  (`/api/v1/org/system/backup-schedule`), list the backups and ask for one now (`/api/v1/org/system/backups`). System
  health has a part `backup`, which says when backups are not set up, fail, are overdue, or need a new kit.
- Added: `[backup]` in `platformd.toml` names other stores for backups.
- Security: a lower number of backups to keep takes effect after seven days, no regular backup younger than seven days
  is deleted, and only backups with a valid signature count, so a break-in at the console or the API cannot make the
  worker delete backups. The worker keeps the time of the change in its own folder, which
  `KRISHIV_BACKUP_STATE_DIR` names.
- Changed: the platformd image holds `pg_dump` and `pg_restore` 16 (about 5 MB compressed).
- Upgrade: a migration lets the backup worker write its own records to the install's audit log.
