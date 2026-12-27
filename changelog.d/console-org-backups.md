- Added: the console has a Backups page (Admin, System health, Backups): the schedule, the backups made,
  "Back up now", and the commands that restore a backup, keep the restored install or go back.
- Added: System health names the backups' part and its reasons.
- Fixed: when backups are not set up, the API and System health name the command that sets them up in a compose install,
  `bin/krishiv-host backup init KIT_FILE`.
