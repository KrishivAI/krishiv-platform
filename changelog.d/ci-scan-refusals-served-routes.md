- Internal: the release's API scan accepts three refusals on every route they can come from, not only on those of 0.1:
  `400` for a made-up `page_token`, `412` for a made-up `If-Match` and `422 idempotency_mismatch` for an
  `Idempotency-Key` used again. A test keeps the lists in `schemathesis.toml` equal to `openapi.json`.
