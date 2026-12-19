- Internal: the secrets' store starts: the root key interface and its test suite, the `krishiv-platform-secrets`
  types (sealed values, purposes, a webhook's signing secret) and the store's tables. Nothing serves them yet.
- Upgrade: the migration `20261219120000_secrets_store` adds the tables `secrets`, `org_keys`, `secret_versions` and
  `root_key_checks`, and records a new install id `secrets.install_id` in `install_settings`; no existing row changes
  its meaning and there is nothing to do.
