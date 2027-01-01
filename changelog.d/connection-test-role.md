- Added: connection tests run in the Docker Compose install. A new service, `external`, signs in to the database with a
  user id and a network of its own, and without the platform's keys and passwords. Its file `external.toml` says which
  addresses no test may connect to.
- Added: the service `external` also reads the schemas, tables and columns of a registered database, so the catalog
  shows them in the Docker Compose install.
- Added: the option `tls_ca` of a PostgreSQL connection, the certificate of the authority that signed the server's, for
  a server whose certificate is not from a public authority.
- Changed: a PostgreSQL connection with `tls` set to `verify-ca` needs `tls_ca`; without it the request is refused.
- Upgrade: the Compose form has a fourth image, `dataplane`, and needs the file `external.toml` beside `compose.yml`.
  `docs/operations/upgrade.md` has the step.
