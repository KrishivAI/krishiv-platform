- Added: request limits. With `[limits] enabled = true` in `platformd.toml`, a person, a service principal or an
  organization that calls the API too fast gets `429 rate_limited` with `Retry-After`. `GET /api/v1/limits` shows the
  limits and what is left of them. They are off by default.
