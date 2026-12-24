- Added: `GET …/saved-queries/{saved_query}/export`, `…/dashboards/{dashboard}/export` and `…/alerts/{alert}/export`
  answer with the object as a `krishiv.yaml` project writes it: its address and its spec.
- Internal: saved queries, dashboards and alerts implement the project kinds' check and live read, and one that a
  project declares refuses an edit, a restore and a delete with `409` `KRISHIV_OBJECT_MANAGED_BY_PROJECT` (an alert
  can still be turned on and off). No project can declare one yet.
- Upgrade: the migration lets a project own saved queries, dashboards and alerts; it changes no row.
