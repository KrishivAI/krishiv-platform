- Added: the organization directory: service principals and their tokens, teams and members, and people (add,
  rename, reinvite, reset credentials, end every session, deactivate with `reassign_to`, reactivate, what a person
  owns) under `/api/v1/org/`. An add, a reinvite and a reset take only a console session (`403 session_required`
  for a token): each hands out a code that makes credentials. A service principal that owns objects, or holds
  grants, roles or memberships, is not deleted (`409 principal_in_use`), and a person who never accepted their
  invitation is reactivated as `pending`.
- Added: `platformd serve` serves the OIDC provider routes (`/api/v1/org/oidc-providers`, `:test` included), so an
  organization admin can add the provider its people sign in with.
- Fixed: two changes of the directory that cross in the database answer `503` (retry) instead of `500`.
- Upgrade: one migration adds a unique index on team names within an organization. 0.1 has no route that makes a
  team, so no install has names that clash.
