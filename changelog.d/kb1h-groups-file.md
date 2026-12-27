- Added: a Kubernetes member starts with the compute's resource groups document. The platform writes it into the
  member's settings ConfigMap as `resource-groups.json`; `krishiv.workload.resourceGroups.file` names it. The
  file is read-only for the member. A member without a document has no file and no setting.
