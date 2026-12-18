- Added: the organization directory: service principals and their tokens, teams and members, and people (add,
  rename, reinvite, end every session, deactivate with `reassign_to`, reactivate, what a person
  owns) under `/api/v1/org/`. An add and a reinvite take only a console session (`403 session_required` for a
  token): each hands out a code that makes credentials. **The code cannot be accepted yet** (the accept route is not
  served), so an invited person gets in by a first sign-in with the organization's OIDC provider, and
  `:reset-credentials` is not served until a code can be accepted. A service principal that owns objects, or holds
  grants, roles or memberships, is not deleted (`409 principal_in_use`), and a person who never accepted their
  invitation is reactivated as `pending`. `reassign_to` takes a new owner who is a member of every workspace where
  the person owns something; until the member routes are served, only a person who made the workspace, or the setup
  admin of its first one, is a member. Objects in a deleted workspace stay as they are and hold up neither change.
- Added: `platformd serve` serves the OIDC provider routes (`/api/v1/org/oidc-providers`, `:test` included), so an
  organization admin can add the provider its people sign in with.
- Fixed: two changes of the directory that cross in the database answer `503` (retry) instead of `500`.
- Upgrade: one migration adds a unique index on team names within an organization. 0.1 has no route that makes a
  team, so no install has names that clash.
