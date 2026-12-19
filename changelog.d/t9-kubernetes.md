- Internal: the `KrishivCompute` custom resource, its operator (the reconcile loop and the `krishiv-operator --config`
  binary, not yet run against a cluster) and a Helm chart skeleton. The chart's
  NetworkPolicy lets only `platformd` connect to compute members. Nothing runs on Kubernetes yet.
