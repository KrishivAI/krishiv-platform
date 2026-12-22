- Internal: the `KrishivCompute` custom resource, its operator (the reconcile loop and the `krishiv-operator --config`
  binary) and a Helm chart skeleton. On a real cluster only the resource's schema and its Pod and Service are checked
  (a server-side dry run); no member has run there yet. The chart's NetworkPolicy lets only `platformd` connect to compute
  members.
