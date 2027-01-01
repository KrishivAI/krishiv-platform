- Added: SQL on a compute creates, replaces, reads and drops metric views in the workspace's catalogs, each within the
  person's own grants. It needs an engine of 0.4.0 or later and `KRISHIV_COMPUTES_LOCAL_ENGINE_METRIC_VIEWS=true`
  (off by default: an older engine does not start with the setting it adds).
- Changed: a metric view write makes every check of the request, the name and the catalog before it answers that the
  name is taken, and `if_version` applies only to a name whose holder the caller sees. A load or drop of a metric view
  the caller does not see leaves a denied record, as for views, and only a caller who may change a metric view locks it.
