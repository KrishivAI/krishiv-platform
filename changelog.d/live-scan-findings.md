- Fixed: `openapi.json` now documents only the routes `platformd serve` answers. The routes of later releases (people,
  teams, service principals, OIDC providers, grants, the key set and others) had been listed although every call to
  them was `404`.
- Changed: the API document states the rules the server checks: the operation id's form, the `If-Match` form, the passkey
  credential's WebAuthn shape, workspace names, and the setup and device sign-in fields.
- Security: every console answer carries `Cross-Origin-Embedder-Policy: require-corp`, `Cross-Origin-Resource-Policy:
  same-origin` and a `Permissions-Policy` that allows passkeys and copying a secret and turns every other powerful
  browser feature off.
- Internal: release scans have two exceptions, each with its reason (owner decision 2026-12-16). ZAP rules 10049 and 10109 are
  informational. Schemathesis accepts `400` for a made-up `page_token` on the list routes and for an unknown code on
  `POST /api/v1/auth/token`.
