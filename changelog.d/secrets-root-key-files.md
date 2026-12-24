- Added: the root key of the stored secrets. `krishiv admin init` makes its file (`KRISHIV_ROOT_KEY_FILE`, on the data
  volume in the compose form and the Helm chart), `krishiv admin root-key add <file>` makes the next one, and `platformd`
  moves the organization keys to it within the hour. A start with a missing or different root key is refused. Back the
  file up apart from the database.
- Added: the metric `krishiv_platform_secrets_rotation_failures_total`, for alerts on key rotations that fail.
- Fixed: one stored secret or organization key that does not open no longer stops the others from moving to a new key.
  It stays under the old key, and the log names a secret once in each run of `platformd`,
  and an organization key in every pass while secrets are still under it.
