- Fixed: `krishiv admin init`, the command the console, the API's answers and the docs name for a new setup link,
  now works in both install forms: the single binary reads it as `platformd init`, and the compose form's
  `krishiv` script runs `platformd init` in its container, with the same flags (`--recover`, `--print-link`,
  `--no-link`, `--region`, `--cell`). Its errors name the command that was typed.
- Changed: the setup-link conflict and the single sign-on not-ready answers say to run "krishiv admin init".
