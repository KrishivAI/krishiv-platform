- Added: device sign-in for the CLI and drivers (RFC 8628): `POST /api/v1/auth/device` answers a device code, a
  user code, the console's device page (`verification_uri`, at the configured console address) and the page with
  the code filled in (`verification_uri_complete`); the tool polls `POST /api/v1/auth/token` with `grant_type`
  `device_code` and gets a CLI token once you approve at `/api/v1/me/device-requests/{user_code}:approve` (or
  `:deny`) from a console session. Lookups are limited per person and per address. New classes
  `KRISHIV_AUTHORIZATION_PENDING`, `KRISHIV_SLOW_DOWN`, `KRISHIV_ACCESS_DENIED`, `KRISHIV_EXPIRED_TOKEN`,
  `KRISHIV_INVALID_GRANT`, `KRISHIV_UNSUPPORTED_GRANT_TYPE`.
- Added: `DELETE /api/v1/me/tokens/current` ends the token the request presents (the CLI's sign-out); a console
  session is refused `400` `KRISHIV_NOT_A_TOKEN`.
- Upgrade: a migration adds the device requests table; nothing to do.
