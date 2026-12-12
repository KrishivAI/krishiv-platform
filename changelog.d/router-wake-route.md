- Internal: `POST /internal/v1/computes/{compute}:wake`, the router's wake call on the program-internal listener: it
  starts a stopped compute once per 30 s over all copies of `platformd` with a `compute.start` record (actor
  `router`), answers `409` with the start gate's error class when a start is refused, and limits wakes to 20 per
  compute per hour and 3 per source address per 10 minutes (`429`). Not mounted yet.
- Upgrade: a migration adds the `compute_wakes` table; its rows are removed after an hour.
