- Added: `platformd serve` serves the grant routes (`/api/v1/w/{ws}/grants`, `access:explain`, `shared`), the
  workspace and organization role bindings and the organization grants (`/api/v1/org/grants`). For now grants can
  be read, changed and explained on the workspace object only: every other kind (`compute/...`, `catalog/...`,
  `job/...`) answers `404` until its module registers its resolver, and `shared` leaves such rows out. Until serve
  decides with the full access decision, an organization admin who is not a member of the workspace gets `403` on
  `GET …/grants`, `POST …/access:explain` and `GET …/shared`, as on serve's other workspace routes.
  **Three rights are stored but have no effect on serve's routes yet:** a role bound to a team, `USE` granted to a
  person who is not a member of the workspace (both still get `404`), and `MANAGE` on the workspace given by a grant
  (`403` on the grant and role routes). `access:explain` answers that they hold. Until serve decides with the full
  access decision, add the person as a member and bind the role to the person.
- Fixed: a change of a workspace or organization role is decided again under its locks, so an admin who loses the role
  at that moment can no longer write one more change. Roles of a person who is not a member of the workspace, and any
  role of an agent but `viewer`, no longer count for serve's routes, as in the full access decision.
