- Added: secrets through the API. `POST /api/v1/w/{ws}/secrets` stores a password or a Git token in a schema, encrypted,
  `POST …/secrets/{id}:rotate` replaces its value, `GET …/secrets` lists the secrets that the caller may see, and
  `PATCH …/secrets/{id}` changes the comment. No call gives a value back. An install without a root key answers `503`
  to the first two.
- Added: the console's secrets page, under the workspace's settings: add a secret, replace its value, change its comment,
  drop it.
- Upgrade: an install from before the root key has none; make it before you store a secret (`docs/reference/install.md`,
  "The root key").
- Fixed: a request that carries a password or a one-time code (`password:change`, `totp:finish`, the sign-ins) ignores
  its `Idempotency-Key`, so no hash of the secret is kept, not even while the call runs.
