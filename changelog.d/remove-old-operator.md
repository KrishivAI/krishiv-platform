- Removed: the platform's own Kubernetes operator, with its `KrishivCompute` resource definition, the `krishiv-crds` chart
  of this repository, the `operator` values of the `krishiv` chart and the `ghcr.io/krishivai/operator` image. The
  engine's operator runs every compute.
- Upgrade: on Kubernetes, delete the `KrishivCompute` objects that you made yourself before the upgrade, while the old
  operator still runs: this version has no operator for them. Take the `operator` section out of your values file. After
  the upgrade, run `helm uninstall krishiv-crds -n krishiv`; the definition itself stays until you delete it with
  `kubectl delete crd krishivcomputes.compute.krishiv.ai`.
