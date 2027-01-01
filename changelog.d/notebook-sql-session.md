- Added: the SQL cells of a notebook share one session on the compute, so the catalog and schema set with `USE` last
  from one cell to the next. Settings and temporary views still last for one cell. `POST /api/v1/w/{ws}/statements`
  takes the notebook's session as `notebook_session_id`.
- Upgrade: a migration adds the `notebook_engine_sessions` table; no action is needed.
