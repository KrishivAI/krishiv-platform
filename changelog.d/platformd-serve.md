- Added: `platformd serve`. It checks each database role (`KRISHIV_DATABASE_{APP,XORG,POSITION,HOUSEKEEPING}_URL_FILE`),
  refuses a schema this release may not run on (the compatibility row), makes the missing records partitions, then serves the public
  listener (`KRISHIV_LISTEN_PUBLIC`: the version, operations and tenancy routes) and the ops listener (`KRISHIV_LISTEN_OPS`: `/livez`,
  `/readyz`, `/metrics`) and runs the housekeeping loop until SIGTERM or SIGINT. On a stop `/readyz` answers `503` at once, the public
  listener stops accepting and drains, and the ops listener stops after it. Until sign-in and the access decision land, every route that
  needs a credential is refused.
- Added: `platformd status --json --form compose|binary [--host-reason public_port_not_loopback]` prints the
  install's status line (I5): ready from `/readyz` and the host's publish-line check, `setup` `done` once the
  organization's row exists (`pending` before, `unknown` when the store cannot be read); exit 0 only when ready.
- Added: `platformd serve` reads the object store the install gives (`KRISHIV_OBJECT_STORE_URL`, `_BUCKET`,
  `_CREDENTIALS_FILE` holding `{"access_key_id","secret_access_key"}`, optional `_REGION`, default `us-east-1`) and
  refuses to start when one is set without the others or any is malformed; none set means no object store.
- Added: `platformd migrate` applies the store's migrations as the migration owner, whose URL only it reads
  (`KRISHIV_DATABASE_OWNER_URL_FILE`), under the migrator's advisory lock; a second run changes nothing, and
  another role, a skipped release or a newer schema is refused before any write.
- Added: `platformd status --json` names the telemetry mode (`"telemetry":"off"`; this release sends none).
