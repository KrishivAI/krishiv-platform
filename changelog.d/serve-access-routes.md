- Added: `platformd serve` serves the grant routes (`/api/v1/w/{ws}/grants`, `access:explain`, `shared`), the
  workspace and organization role bindings and the organization grants (`/api/v1/org/grants`). For now grants can
  be read, changed and explained on the workspace object only: every other kind (`compute/...`, `catalog/...`,
  `job/...`) answers `404` until its module registers its resolver, and `shared` leaves such rows out. Until serve
  decides with the full access decision, an organization admin who is not a member of the workspace gets `403` on
  `GET …/grants`, `POST …/access:explain` and `GET …/shared`, as on serve's other workspace routes.
