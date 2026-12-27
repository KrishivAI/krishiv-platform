- Added: `platformd admin init --program-secret <program>:<role>:<path>` writes a bootstrap secret file for one of the
  install's programs (`--rotate` keeps the old secret working for 24 hours, `--rotate --now` drops it at once), and
  `platformd admin program-secret list|remove` shows and removes them. No route accepts these secrets yet.
