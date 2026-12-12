- Added: install the platform on Kubernetes with one Helm chart (`platformd`, the compute operator, the router);
  each compute runs as pods in the `krishiv-computes` namespace. Also new: compute policies per team or person,
  with a compliance list of the computes outside them; the organization's quotas; workload profiles; a Python
  environment per compute; and drain-and-replace engine upgrades with rollback.
