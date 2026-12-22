- Internal: identity signs a statement assertion (`at+jwt`, ES256, 24 hours, audience `krishiv:member:<id>`, scope
  `statement:<id>`) and a 15-minute statement token, and verifies the assertion against the compute-internal
  listener's own issuer; the HTTP caller has a `statement` token kind that names its statement and principal. A
  rotated-out signing key now stays served for 25 hours, so an assertion signed just before a key change still
  verifies (C-6).
- Internal: the compute-internal listener serves the statement token exchange under
  `/internal/compute/v1/statement/`: `POST /token` (RFC 8693) trades an open statement's assertion for its
  statement token, and `GET /keys` serves the key set. Every refusal is the same `400 invalid_grant`; each exchange
  writes one `token.act_as` audit record; a source-address limit applies before any database read and a member limit
  after the assertion verifies, and both count refusals in `krishiv_platform_statement_exchanges_limited_total`
  (C-6).
- Internal: a compute member's row records how its catalog calls name the person they act for
  (`compute_members.act_as_path`, `member_token` for every existing row). On a `statement` member the Iceberg routes
  take only a statement token for an open statement of that member and owner, and refuse the member's own token and
  `x-krishiv-act-as-user`; on both paths a statement older than 23 hours no longer opens the catalog (C-6).
- Internal: one check in the compute manager decides whether a member may run customer code (Python UDFs,
  artifacts): only on the `statement` path, with the engine's Python sandbox on and walled off from the
  compute-internal listener, and as its own OS user. No released engine has that sandbox, so no compute runs
  customer code yet (C-6).
- Internal: a statement has a 23-hour time limit counted from submission, queue time included. At the limit the
  statement housekeeping ends the row as failed with `KRISHIV_STATEMENT_TIME_LIMIT` ("it may have run in part"),
  then asks the engine to cancel it, best effort (C-6).
- Internal: the engine client sends a statement's assertion on every Spark Connect call in
  `x-krishiv-act-as-token`, beside the plain user metadata, which the engine compares with the assertion; a call
  without one sends no token. `platformd` signs one for each call of a statement on a `statement`-path member (the
  submit, every follow, cancel and release, the housekeeping's too), with the row's creation time as its `iat`, the
  session mode's groups, the compute-internal listener as issuer and the program certificate's name as actor; before
  the signer is loaded or the listener is bound, and on `member_token` members, calls go without (C-6).
- Internal: a member on the `statement` path gets catalog settings for delegated auth: every catalog exchanges the
  statement's assertion at the compute-internal listener's `/internal/compute/v1/statement/token`, and the member
  checks the assertion against that listener's issuer, its own `krishiv:member:<id>` audience and the listener's key
  set (ES256, at most 24 hours); its catalogs read no member token. The path is fixed when the member starts and
  written with its create. `platformd` starts members on it only with
  `KRISHIV_COMPUTES_LOCAL_ENGINE_STATEMENTS=true` (default `false`: no released engine takes these settings yet, and
  a `statement` member on such an engine fails its start) and with catalogs wired; Kubernetes members stay on
  `member_token` (C-6). A job's SQL task sends no signed assertion yet, so its catalog calls are refused on a
  `statement` member; on `member_token` members jobs work as before.
