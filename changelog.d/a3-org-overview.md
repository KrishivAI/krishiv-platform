- Added: the organization area opens on an Overview for its administrators. One page shows what needs attention, how many
  people, teams, service principals and active tokens there are, how people sign in, the workspaces and the
  administrators; a count links to the page behind it when there is one.
- Added: `GET /api/v1/org/overview` answers the same facts in one call, for administrators of the organization. Its
  `attention` list names a system check that is not in order, an organization with a single administrator, people whose
  password must be reset, and invitations that have expired or expire within two days.
- Changed: the Admin entry of the menu opens the Overview at `/org`; People stays at `/org/people`.
  Audit and System health stand in the menu's second group now.
