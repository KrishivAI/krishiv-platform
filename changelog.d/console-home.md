- Added: `GET /api/v1/w/{ws}/home`, the console's Home in one call: the caller's ten newest items, failed runs,
  first steps (done of total) and the workspace's `default` compute with its page state, size and idle timeout
  (null when there is none). Each module fills its own section in the workspace's read transaction.
- Fixed: after an update of the console, resting the pointer on a link no longer reloads the open page when the
  link's page has new files. The click loads it.
