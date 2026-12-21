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
