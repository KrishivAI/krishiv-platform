- Added: `GET /api/v1/auth/keys` answers the platform's public signing keys as a JWKS, so an engine or your own service
  can check the tokens the platform signs.
- Added: `POST /api/v1/w/{ws}/computes/{compute}/tokens` answers a compute token, good for 15 minutes, and
  `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens` a statement token, good for 5, to a caller who holds
  `RUN` on the compute. The computes that the platform starts do not accept these tokens yet.
