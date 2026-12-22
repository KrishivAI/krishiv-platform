- Internal: the database role `krishiv_platform_backup`, which reads every row, writes nothing and cannot
  log in yet, and the tables of the backup schedule and the backups. No command or page uses them yet.
- Upgrade: a migration adds the tables `backup_schedule` and `backups`; the schedule is off. The role
  `krishiv_platform_backup` is not needed to upgrade, and an install made earlier does not have it. If a role of that
  name exists with other rights than the role bootstrap gives it, `platformd migrate` refuses to run and names them.
