- Added: the preview Helm chart can run computes and store data: `computes.*` names the engine's image, and `storage.*`
  the place of managed tables and an object store. Computes on Kubernetes do not reach managed tables yet.
- Added: on Kubernetes, each organization's computes can run in a namespace and on nodes of its own
  (`computes.namespacePrefix`, or `KRISHIV_COMPUTES_KUBERNETES_NAMESPACE_PREFIX`), and with a RuntimeClass
  (`computes.runtimeClass`, or `KRISHIV_COMPUTES_KUBERNETES_RUNTIME_CLASS`). Whoever runs the cluster makes the
  namespaces and the nodes. The chart closes those namespaces to connections from elsewhere.
- Changed: the preview Helm chart's network policies for computes stay after `helm uninstall`. Stop every compute first,
  and delete the policies when the namespace has no members left.
- Fixed: `platformd doctor` reports computes that need `KRISHIV_LISTEN_COMPUTE_INTERNAL` when it is not set.
- Upgrade: the preview Helm chart needs revision 5 of the engine's `KrishivCluster` definition. Upgrade
  `krishiv-engine-crds` and the engine's operator first.
- Internal: a program that links `platformd` can bring a compute backend of its own.
