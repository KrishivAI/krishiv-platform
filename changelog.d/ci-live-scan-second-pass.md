- Internal: the release's API scan runs the four operations that revoke the caller's own token or session in a second
  Schemathesis pass after the main one (same seed), so the main pass keeps its token; `schemathesis.toml` accepts `412`
  for a made-up `If-Match` on `PATCH /api/v1/me` and `/org`, and `422 idempotency_mismatch` on the nine POSTs the scan
  reaches that take an `Idempotency-Key` (eight in the main pass, `sessions:revoke-all` in the second).
