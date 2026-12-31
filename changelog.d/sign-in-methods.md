- Added: a build of the platform can add sign-in methods beside passwords, passkeys and OpenID Connect
  (`Extensions::sign_in`). Their providers are in the new field `providers` of `GET /api/v1/auth/methods` and on the
  sign-in and invitation pages, and in `sign_in.providers` of `GET /api/v1/org/overview`; a sign-in goes through
  `POST /api/v1/auth/providers/{provider}:begin` and `/api/v1/auth/providers/{provider}/callback`. The standard build
  adds none, and its lists are empty.
