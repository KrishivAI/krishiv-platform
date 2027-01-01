- Added: `krishiv-router` checks the network allowlist of a workspace. A connection from an address the list does not hold
  is closed before it reaches or starts a compute, and is audited as `network.connection.refused`. A change of the list
  counts for new connections; open ones stay. Nothing in the Docker Compose files or install scripts starts a router yet.
- Changed: `router_id` in the settings of `krishiv-router` has at most 128 bytes and no control characters.
