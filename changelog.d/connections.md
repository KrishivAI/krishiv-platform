- Added: connections. `/api/v1/w/{ws}/connections` lists, makes, shows, changes and deletes the connections of a
  workspace to PostgreSQL databases outside the platform. The password is a secret of the catalog and the
  connection holds only its name; who sends the password to another host must be able to read that secret. Grants of
  `USE` and `MANAGE` on a connection work with the grants routes. The connections of a person who leaves go to the
  person named to take over their objects. Nothing connects to the database yet.
- Fixed: the owner of an object, and who holds `MANAGE` on it, can grant and take back rights on it with
  `/api/v1/w/{ws}/grants`. Until now only an admin of the workspace or the organization could.
- Upgrade: one migration adds the table `connections`.
