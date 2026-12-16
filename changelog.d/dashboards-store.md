- Internal: the dashboards module stores saved queries and dashboards (`saved_queries`, `dashboards`,
  `object_versions` under row security), with a version kept per save (the same author's saves within a minute share one) and writes under `If-Match`.
  A save that names a saved query the workspace does not have, or an empty inline statement, is refused.
