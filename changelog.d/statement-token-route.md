- Added: `POST /api/v1/w/{ws}/computes/{compute}/statement-tokens` mints a ten-minute token whose audience is that one
  compute (`krishiv:cmp:<ws>/<cmp>`), for a caller with `RUN` on it, limited per compute and per principal, and
  recorded on the compute (`token.statement`). Until computes serve statements, the route answers
  `409 KRISHIV_STATEMENTS_UNAVAILABLE` with the reason after its access checks, and mints nothing.
