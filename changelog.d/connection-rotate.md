- Added: `POST /api/v1/w/{ws}/connections/{con}:rotate` replaces the password of a PostgreSQL connection. The new password
  is tested first and saved only when the test passes; until then the old one stays in use. The part of the data plane
  that runs the test comes with a later change; until then a rotation ends with `KRISHIV_CONNECTION_NO_WORKER`.
- Fixed: a request that carries a password or a one-time code (`password:change`, `totp:finish`, the sign-ins) ignores
  its `Idempotency-Key`, so no hash of the secret is kept, not even while the call runs.
