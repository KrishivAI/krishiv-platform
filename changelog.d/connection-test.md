- Added: `POST /api/v1/w/{ws}/connections/{con}:test` asks for a test of a PostgreSQL connection, as it is saved or with
  changes that are not saved. The operation lists each check and what to do about one that failed. The part of the data
  plane that runs the test comes with a later change; until then a test ends with `KRISHIV_CONNECTION_NO_WORKER`.
- Upgrade: one migration adds the table `connection_tasks`.
- Changed: the manifest of the connector `postgres` names its fourth check `database`, not `version`.
