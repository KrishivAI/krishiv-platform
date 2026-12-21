- Changed: the query list and `GET /api/v1/w/{ws}/queries/{query_id}` leave out a query that no compute member has sent an
  event of yet (`404` by id), normally for the seconds between a job's submit and the engine's first record; `member_id`
  stays on every query.
- Fixed: a query whose records come after the platform ended it keeps the time it ran: a late `Started` fills a missing start,
  and the engine's end record gives the start when the `Started` was lost. A query cancelled in the queue gets none.
- Added: a query of a job's SQL task is in the live queries with its job, run and task before it is submitted, and ends
  there when no engine event tells of it. A job is charged only for queries that ran as its run's principal.
- Upgrade: the migration `20261221090000_records_member_null` lets `member_id` be null in `query_live` and `query_history`; and
  `20261221100000_jobs_query_live` adds two indexes; nothing to do.
