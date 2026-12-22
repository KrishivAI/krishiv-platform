- Added: `platformd serve` serves the caller's sign-in credentials: `GET /api/v1/me/credentials` lists them (kind, name,
  remaining recovery codes, created and last used); `POST /api/v1/me/credentials/password:change` changes the password and ends
  the caller's other sessions (a wrong current password is `400` class `KRISHIV_WRONG_PASSWORD`; under
  `passkey_only` or `oidc_only` it is `403` `KRISHIV_PASSWORD_SIGN_IN_OFF`); `DELETE /api/v1/me/credentials/{credential}`
  removes one, and removing the last second step the organization's sign-in setting needs is `409`
  `KRISHIV_LAST_SECOND_STEP`; `POST /api/v1/me/credentials/{credential}:rename` renames a passkey or authenticator app (a password
  or recovery codes are `400` `KRISHIV_NOT_RENAMABLE`).
- Added: `platformd serve` serves `GET` and `PUT /api/v1/org/settings/{key}` for a closed list of keys: `sign_in.methods`
  (default `password_and_second_step`), `session.idle_minutes` (15 to 43,200, default 720) and `token.max_days` (1
  to 365, default 365). An unknown key is `404`; an unset key reads its default at version 0. `PUT` takes `If-Match`
  (a stale version is `412`), needs an organization admin and is audited as `org_setting.set`. A `sign_in.methods`
  value that would leave an active organization admin with no way to sign in is `409`
  `KRISHIV_ADMINS_WOULD_LOSE_ACCESS`, naming each admin in `details.admins`, and changes nothing.
- Changed: a session's idle limit is now the organization's `session.idle_minutes` (12 hours when unset).
- Changed: the console's profile and sign-in pages read the error class (`KRISHIV_WRONG_PASSWORD`,
  `KRISHIV_LAST_SECOND_STEP`, `KRISHIV_ADMINS_WOULD_LOSE_ACCESS`) the server sends with these refusals.
