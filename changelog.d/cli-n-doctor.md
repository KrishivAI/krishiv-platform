- Added: `platformd doctor [--json]` checks the database roles, the schema version, the
  compute settings with their delegated cgroup,
  the `KrishivCompute` definition in the cluster, and the telemetry mode on the installation's host, and exits 0 (ok), 1 (warning) or 3 (failure). It changes nothing.
