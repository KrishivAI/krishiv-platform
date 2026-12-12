- Fixed: `GET /api/v1/org` and `PATCH /api/v1/org` answered `403 permission_denied` to every caller, the
  organization admin included: the access check took only paths under `/api/v1/org/` for organization routes.
  The organization admin reads and changes the organization again; a member reads it.
