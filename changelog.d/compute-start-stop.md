- Fixed: a stopped compute starts without waiting for the loop's 10 second timer between the steps of a start.
- Fixed: a query that runs when its compute stops gets the promised 5 minutes also on a local or Docker compute. The
  engine used to end it after its own, shorter default.
- Added: a compute that cannot start yet says why, on `GET .../computes/{compute}` (`start_waiting`) and in its events.
- Fixed: with a router domain set, `platformd`'s listeners held all 8 connections of its cross-organization pool, and
  the background work stopped. The pool has 17 now.
- Upgrade: one `platformd` opens up to 52 database connections, before 33, and one more for each pipeline that is
  being deployed. Check `max_connections` of your Postgres.
