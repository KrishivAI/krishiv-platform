- Internal: the catalog's Iceberg REST routes under `/iceberg/v1/`: `getConfig` by warehouse (the answer's
  `prefix` holds the workspace's and the catalog's ids), namespaces listed, created, loaded, checked, changed and
  dropped, tables listed, checked, renamed and dropped, each call in one workspace transaction behind the access
  checker's view (a hidden object is the same `404` as an absent one, a missing verb is `403`). `platformd` mounts
  them once the decision function exists.
