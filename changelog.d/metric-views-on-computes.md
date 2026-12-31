- Added: SQL on a compute creates, replaces, reads and drops metric views in the workspace's catalogs, each within the
  person's own grants. It needs an engine of 0.4.0 or later and `KRISHIV_COMPUTES_LOCAL_ENGINE_METRIC_VIEWS=true`
  (off by default: an older engine does not start with the setting it adds).
