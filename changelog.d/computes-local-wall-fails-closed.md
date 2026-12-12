- Fixed: a `local` backend with `compute.local_users` and the log writer no longer declares
  `separates_customer_code` while a member directory's `member.json` or `state.json` does not read; such a member
  counts as outside the wall until it is deleted (a directory with neither file, a `create` cut short, is skipped).
