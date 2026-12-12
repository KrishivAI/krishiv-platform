- Added: workspace create, list, get, rename, delete with a 7-day grace period, `:restore` and `:retry`
  (`/api/v1/org/workspaces`). Create checks the name first (ASCII, not an id's form, not reserved: `400` with
  `KRISHIV_NAME_RESERVED`), then answers `202` with an organization operation; the workspace starts `creating`
  with an endpoint label of its own. A deleted workspace's name is free at once; a restore whose name was taken
  meanwhile is `409` and takes a new `name`. Every change is an organization admin's, and a rename also the
  workspace's admin's: `403` for a member who sees the workspace, `404` for anyone else.
- Added: the `workspace.create` runner (housekeeping work `tenancy.workspace_create`, every 5 s). It runs each
  module's setup step for a `creating` workspace (20 s shared by the steps of one attempt), makes the creator its
  `admin` (and its member when a person), and moves it to `active`. A failed attempt is retried with backoff (5 s
  doubling to a minute) and its error shows in the operation's `progress`; the next workspace is not held up.
  After 10 minutes every open create of the workspace is `failed`, and the workspace goes `deleting` with its
  purge due at once, so its name is free (`workspace.create_failed`); the purge path removes the row. The first
  workspace, `default`, stays `creating` until `:retry`, which waits (`409 not_ready`) while a create is open.
- Added: `GET` and `PATCH /api/v1/org` (the caller's organization; a rename is an organization admin's, 1 to 100
  characters with no control or format characters, `If-Match` checked, `organization.renamed`; the same name
  writes nothing), and a workspace's settings, `GET` and `PUT /api/v1/w/{ws}/settings/{key}` for `run_code`,
  `kernel_secrets` (both default false), `kernel_internet` (default true), `compute.default` (a compute id or
  null, default null), `schema.personal_quota_bytes` (bytes or null, default 100 GB),
  `results.download_max_rows` (at least 1, default 1,000,000) and `statement.read_threshold_bytes` (bytes,
  default 10 GB). An unset key reads as its default at version 0; a `PUT` is an organization admin's or the
  workspace admin's (`403` for another member), checks the value's shape (`400`, field `value`) and `If-Match`
  (`412`), and writes `workspace_setting.set` with the setting's own id as subject. Any other key is `404`.
