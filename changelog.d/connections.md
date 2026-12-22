- Added: connections. `/api/v1/w/{ws}/connections` lists, makes, shows, changes and deletes the connections of a
  workspace to PostgreSQL databases outside the platform. The password is a secret of the catalog and the
  connection holds only its name; who sends the password to another host must be able to read that secret. Grants on
  connections (`USE`, `MANAGE`, `CREATE FOREIGN CATALOG`) work with the grants routes. Nothing connects to the
  database yet.
- Upgrade: one migration adds the table `connections`.
