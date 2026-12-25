- Added: the network allowlist of a workspace, `GET` and `PUT /api/v1/w/{ws}/network/allowlist` (a mode and up to 200
  networks) and `POST /api/v1/w/{ws}/network/allowlist:test`. A saved change reaches the router at once and is audited
  as `network.allowlist.update`.
- Added: `platformd`'s side of the router's reports: a connection the network allowlist refused is audited as
  `network.connection.refused` with its repeats counted, and the bytes each compute passed are kept per hour.
