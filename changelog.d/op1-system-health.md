- Added: on a self-hosted install, `GET /api/v1/org/system/health` tells an organization admin whether the install itself works,
  part by part: `database` (the app pool, `SELECT 1`, whether the schema matches this binary), `storage` (the storage
  root is still the folder `platformd` started with, and a probe file can be written), `signing_key` (time left on
  the install authority's issuing certificates), `collector` (`unavailable`: this release starts no records collector)
  and `disk` (free space under the storage root and the authority folder). Every part that is not `ok` has a `fix`
  line naming the setting, command or log word to look at. The answer also gives the version and the schema's releases.
  The page is read once at a time and kept 10 seconds; a part stuck on a hung mount is not started again until it ends.
- Changed: `GET /api/v1/w/{ws}/health` reads each workspace once at a time; callers that arrive while a read runs
  take its answer. Its `top_failures` shows only well-formed error classes.
