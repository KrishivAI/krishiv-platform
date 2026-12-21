- Added: a Kubernetes member starts with the compute's resource groups document. The platform writes it into the
  member's settings ConfigMap as `resource-groups.json`; the operator copies it once into a writable volume and sets
  `krishiv.workload.resourceGroups.file`, so the engine can replace it. A member without a document has no file and no
  setting.
