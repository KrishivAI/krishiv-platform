- Added: `platformd` serves `POST /internal/compute/v1/records:ingest` on the compute-internal listener, and collects the
  query events of the `local` backend's members without a local user into query history. Deleting such a member waits for
  its last records. Query events of Docker and Kubernetes members are not collected yet.
