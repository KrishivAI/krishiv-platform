- Changed: on Kubernetes, `platformd` now makes a `KrishivCluster` object for each compute, which the engine's own
  operator runs, in place of a `KrishivCompute`. Install the engine's operator in the compute namespace before the
  upgrade, with `copiedLabels` naming `krishiv.ai/member` (the members' network policy selects by it) and
  `kueue.x-k8s.io/queue-name` (for Kueue), and `allowedSettings` naming a member's sign-in settings:
  `krishiv.auth.clientCa`, `krishiv.auth.clientCertificates=optional`, `krishiv.auth.mtls.*`,
  `krishiv.auth.principals.*`, `krishiv.auth.roles.*`, `krishiv.auth.impersonation.*` and
  `krishiv.auth.failureThrottle.*`. Without them no member starts.
  If you limit the operator with `allowedImages` or `lowestVersion`, the members' image and version must pass, or the
  compute ends at its start.
  Stop every compute before the upgrade and start it again after: `platformd` no longer has rights on
  `KrishivCompute` objects, so a member left running is not stopped by it.
  `kubectl get krishivcomputes --all-namespaces` lists the objects that are left; delete those of stopped computes.
  The chart refuses the upgrade while one that `platformd` made is left in the compute namespace.
  Give each install a compute namespace of its own.
  This release still installs the platform's own operator and the `KrishivCompute` definition, for objects that you
  made yourself. A later release removes both.
