- Added: `platformd serve` mounts the Iceberg REST catalog (`/iceberg/v1/`) and the statement routes
  (`/api/v1/w/{ws}/statements`). Until sign-in, the access decision and the engine certificate land, every call to
  them is refused (`401`); the catalog answers in the Iceberg protocol's own error body.
