# krishiv-platform-projects

Layer 3, project deployments: the platform half of `krishiv plan`,
`deploy` and `rollback`. Not `/apps/{app}/deployments`, which is another module's. Never another module crate: the crate
that owns a kind of object implements the kind trait of `krishiv-platform-api`, and `platformd` joins them.

- `src/room.rs` who loses stored bytes at a limit: pure, over a snapshot read under the workspace's lock.
  It keeps indexes, so that its work grows with the things stored and not with their square; a test counts it.
- `src/stored.rs` that snapshot from the database, the workspace's lock, writing what went, and the default rollback.
- `src/bundles.rs` storing an upload; its answer's `lost` deployments each need an audit record from the caller.
- `src/suffix.rs` what a person's names end in on a per-person target: made once, never changed.
- `src/reads.rs` what the reads answer and who sees a target. A version is written `sha256:<hex>` everywhere, in a path
  with the `:` as `%3A`.
- `src/download.rs` a deployment's files as a download: its audit record commits before the first byte.
- `src/compare.rs` what a plan changes: last applied, there now and declared, compared. Pure; the kinds read and check
  the objects first. It leaves out the identity that jobs run as.
- `src/drift.rs` what was edited or deleted outside the project since the last deployment: declared objects only, and
  secret-looking values left out.
- `src/plan.rs` what a plan request may hold, checked without the database, and the plan's answer. A kind is served only
  when `platformd` hands its `ProjectKind` (`krishiv-platform-api`) to `Projects::with_kinds`; until then a resource of it
  is a problem of the plan. Rollback plans and the identities of jobs come with the deploy route and the job kind.
- `src/planned.rs` a plan's transaction: the target's rows the first plan makes (with their audit records), what the
  target manages, and the stored plan within the limits.
- `src/routes.rs` the routes. The gate asks only `use` on the workspace; the handler then says who may, and answers `404`
  to the others before it reads an upload's body; a JSON body is read first, and what is refused then does not
  depend on what exists.
- Tables: migration `project_deployments`. **Lock order: the project's row, the name's, the target's, then
  `project_storage`'s.** Nothing takes an earlier one while it holds a later one, and the last is held briefly: read,
  hash and check everything before it.
- A bundle is bytes: never unpacked, never parsed.
