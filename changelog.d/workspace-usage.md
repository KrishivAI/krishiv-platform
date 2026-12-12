- Added: `GET /api/v1/w/{ws}/usage?group_by=&from=&to=`, the Usage page's read: the queries that ended in a range
  (by default the last 30 days, at most 366), with their count, wall time, CPU time and bytes scanned, in total
  and grouped by person, agent, job, compute or day. A workspace admin sees every query, any other member only
  the queries they ran or acted in. The figures come from the query history only (`basis: "queries"`); there are
  no compute-hours yet (`compute_hours: null`).
