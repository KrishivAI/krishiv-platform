- Added: restoring a one-machine install from a backup. `./krishiv restore <backup> --kit <kit file>` puts the
  platform's database and its authority back; `--dry-run` tries the backup and changes nothing. See
  `docs/operations/backup-and-restore.md`.
- Added: a restored install is held until `./krishiv restore release`: no file is deleted, nothing expires and no
  schedule fires. `./krishiv restore --undo` goes back to the install from before while it is held.
- Added: tables written after the backup take no commits (`KRISHIV_TABLE_RECONCILING`) until
  `./krishiv restore accept <table id>`.
- Security: a restore ends every session, and suspends API tokens, agent credentials and OAuth consents, unless
  `--keep-tokens` is given.
- Changed: the platformd image also holds `pg_restore` 16.
- Upgrade: a migration adds the table `restore_epoch`.
