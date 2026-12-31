- Added: `POST /api/v1/w/{ws}/connections/{con}:rotate` replaces the password of a PostgreSQL connection. The new password
  is tested first and saved only when the test passes; until then the old one stays in use. The part of the data plane
  that runs the test comes with a later change; until then a rotation ends with `KRISHIV_CONNECTION_NO_WORKER`.
