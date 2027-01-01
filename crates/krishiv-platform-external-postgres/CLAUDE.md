# krishiv-platform-external-postgres

Layer 1. The one client for a **customer's** Postgres. Our own database is `krishiv-platform-store` over `sqlx`:
never mix the two.
No other crate depends on `tokio-postgres` (`xtask/layers.toml`); take `Client`, `Row` and `types` from here.

- `src/guard.rs` `Guard`: the stream the driver reads. Until the sign-in is over only SCRAM's messages in their order,
  or an error, pass; the rest ends the connection before the driver sees it. After it, only message lengths are checked.
  The server's password rounds are limited too.
  **A new message or method is refused until somebody adds it here with a test.**
- `tls.rs` `ServerTls`: `verify-full` or `verify-ca` over rustls (aws-lc-rs), the certificate's hash for channel binding.
- `connect.rs` `connect`: a socket in, a `Client` and its `Driver` out. The caller resolves the name and applies the
  egress rule; `connect` takes the open socket (`egress.rs` opens one). `Transport::Loopback` checks the socket's peer, not a name.
  The `Driver` drops the server's notices: the driver's own future would log their words.
- `error.rs` `ConnectError`: no text from the server in any of them. A server's own `message`, if a later caller
  needs it, is a field of its own and never part of `Display`.
  The re-exported `tokio_postgres::Error` of a `Client` query does carry the server's words: a caller maps it
  and passes it on to no log or answer.
- `slot.rs` `drop_objects`: drops a pipeline's slot and its own publication. The statement that drops compares the server's
  system identifier, database, plugin and use itself. **It never ends a reader's session** and never touches a
  publication that the customer provided. Running it again after a cut is safe.
- `slot_read.rs` `read_slot`: one slot and the room it has, for the monitor.

Tests: `tests/sign_in.rs` runs a scripted server with its own SCRAM (plain and TLS); no Postgres needed.
`tests/real_servers.rs` runs against real servers.
`tests/slots.rs` drops and reads slots on servers with `wal_level = logical`, one per major version; ignored by default,
`KRISHIV_TEST_LOGICAL_PG_URLS` names them.
