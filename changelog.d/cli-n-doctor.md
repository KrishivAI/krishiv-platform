- Added: `platformd doctor [--json]` checks the database roles, the schema version, the
  compute settings (and, for the local backend, the delegated cgroup),
  for the Kubernetes backend the `KrishivCluster` definition in the cluster, and the telemetry mode on the installation's host, and exits 0 (ok), 1 (warning) or 3 (failure). It changes nothing.
