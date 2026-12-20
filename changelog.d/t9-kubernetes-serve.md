- Added: `platformd serve` runs members on Kubernetes when `KRISHIV_COMPUTES_KUBERNETES_NAMESPACE` is set (with
  `KRISHIV_COMPUTES_KUBERNETES_IMAGE`, pinned by digest, `_ENGINE_VERSION` and `_ENGINE_MEMBER_ID`; optional
  `_EPHEMERAL_BYTES` and `_QUEUE`; needs `KRISHIV_AUTHORITY_DIR`): a compute asked to start gets a
  `KrishivCompute` object. It cannot be set together with `KRISHIV_COMPUTES_LOCAL_ENGINE`. Such a member declares no
  catalogs and clients are given no address for it yet.
