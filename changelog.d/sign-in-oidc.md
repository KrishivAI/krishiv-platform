- Added: the authentication layer of the API (a console session cookie or a bearer token on every request),
  sign-out, a person's own sessions and tokens, the enrol stage of a session that still owes a second step, rate
  limits of the public sign-in routes, the organization's OIDC providers, `GET /api/v1/auth/methods`, and OIDC
  sign-in (`:begin` with a signed state, PKCE and a `__Host-` cookie; the callback binding a verified pending person
  once). This build has no OIDC client yet: an OIDC sign-in answers that the provider cannot be reached.
- Added: the access check of `platformd serve` (organization and workspace roles; a token's cap).
