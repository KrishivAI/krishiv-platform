- Added: saved queries and dashboards over the API: `/api/v1/w/{ws}/saved-queries` and `/api/v1/w/{ws}/dashboards` list, create,
  read, change and delete them. Every save keeps a version, in place of the newest one when the same person
  first wrote that less than a minute ago; `…/versions` lists them, `…/diff` shows what changed between two, and
  `:restore` goes back to one as a new version.
  Every change leaves an audit record (`saved_query.create`, `dashboard.update` and so on), and so does one that is
  refused when it is tried (a taken name, a stale `If-Match`); a request whose body does not read leaves none.
- Internal: the tables for alerts on a saved query (`alerts`, `alert_states`, `alert_evaluations`) and the shapes of the alert,
  dashboard `:run` and object history routes; none of the three is served yet.
- Upgrade: the migration adds three empty tables (`alerts`, `alert_states`, `alert_evaluations`) and changes no existing
  one.
