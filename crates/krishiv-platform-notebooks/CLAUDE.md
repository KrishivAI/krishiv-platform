# krishiv-platform-notebooks

Layer 3, over `krishiv-platform-api`, `-store` and `-types`. Never another module crate: what this one needs from the
catalog, computes and identity goes through the traits of `src/seams.rs`, which `platformd` implements.

- `src/seams.rs`: `Files` (what the caller may do with a file, and its write handles), `Computes` (a compute the
  caller may use), `TicketMint` (the signer and what a presented ticket
  proves), `Contents` (a short URL for a file's bytes).
- `src/shapes.rs`: the request and answer bodies; their doc comments are the API reference.
- `src/sessions.rs`: create, read, switch compute and end a session. `src/kernels.rs`: read, list and stop kernels.
- `src/presence.rs`: who is editing a file. The rules are pure functions over one row (`Presence`); the queries only
  load and store it.
- `src/tickets.rs`: the 60 second ticket of the data plane's notebook paths.
- `src/housekeeping.rs`: ends idle sessions and deletes old rows.
- `src/internal.rs`: the program-internal routes of the data plane's relay: ticket keys, and the read of
  a notebook's file for the person named by the ticket. The URL it answers with lives longer than the ticket.
- `src/routes.rs`: the route entries and the mount. `src/common.rs`: what the others share.

Tables: `20261218110000_notebooks_tables.sql` of the store crate. **Lock order: the person's advisory lock, the session row,
the kernel rows by id. Separately: the presence row, then the file's write handles. Nothing holds locks of both
groups.** A seam that opens a transaction of its own (`Computes`, `HoldsCheck`) is called with none open here.

- Every query of a person's rows names the person; another member gets 404, never 403.
- Never put code, output, a path or a ticket in a row, an event, an audit record or a log line.
  One exception: the catalog's `file.download` record, written when a notebook is read, names the file's path.
- Times that decide something come from the `Clock`; a row's own stamps are the database's `now()`.
- A kernel's change of state writes its `kernel.state` event in the same transaction, with `seq` = the row's version.
