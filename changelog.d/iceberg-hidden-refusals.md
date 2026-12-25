- Security: an Iceberg REST write, register or load that answers `404` because the caller may not see the workspace,
  catalog, namespace or table leaves a `denied` audit record of the hidden object, under the same limits as a `403`.
  The answer is still the one for an object that does not exist.
- Added: the metric `krishiv_platform_iceberg_commit_conflicts_total`: Iceberg commits refused because another commit
  changed the table first or a requirement was not met.
