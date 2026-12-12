- Internal: the in-memory half of the Iceberg commit path: the admission gate's
  flags, the `assert-*` requirements against the stored metadata, the REST table updates applied by Iceberg's
  builder rules, the check that every new path lies under the table's location (manifests read, never
  percent-decoded), and the closed list of veto hooks (quota, expiry floor, sync, pipeline, policy columns,
  tracking). The `updateTable` route, the metadata write and the swap transaction come next.
