- Added: redeeming a setup or recover link makes the first organization admin (or one more) in one transaction;
  the reads behind the people list and a person's page (last sign-in, teams, direct workspaces with the strongest
  role, whether a reset is needed) and behind `GET` and `PATCH /api/v1/me` (theme, a person's own name, time zone), and
  the caller's live tokens and sessions, paged oldest first, the request's session marked, and the caller's
  credentials for the security page (recovery codes as one item with the count left, never a secret).
  Signing in with a password: one failed answer for an unknown address, a wrong password and a person past the
  enrolment window with no second step; a restricted 15-minute session inside the window; a five-minute pending
  second step (five tries) for a person with a one-time code or a passkey; an older password hash is replaced at
  sign-in. Only a full session moves the last sign-in.
  Changing one's own password: a wrong current password changes nothing; the change ends the person's other
  sessions, CLI tokens and pending second steps and keeps the session that asked; refused when the organization
  signs in without passwords.
  Making one's own personal token: the name trimmed and checked as the setup's, the workspaces it is limited to
  checked against the organization's live ones, the end capped by the organization's longest lifetime; the answer
  is the token as the list shows it and its secret once.
  Deleting one's own credential: refused when it would leave no way in that the organization's sign-in setting
  accepts; the recovery codes go as one set and are never refused.
  No route answers yet; mounting follows.
- Upgrade: a migration adds `principals.last_sign_in_at` and `principals.time_zone` (both null for existing rows);
  nothing to do. A migration adds the table `sign_in_steps`; nothing to do.
- Added: `openapi.json` declares the query parameters of `GET …/grants` and `/org/grants` (`object`, required;
  `grantee`, only that principal's rows), `GET …/shared` (`direction`, `kind`), `GET …/members` (`q`, `kind`) and
  `GET …/principals` (`q`, `kind`), so generated clients take them. A route sets them with `RouteEntry::query`;
  the generator refuses a name the path or paging already uses. `PrincipalRef` carries an optional `name`.
