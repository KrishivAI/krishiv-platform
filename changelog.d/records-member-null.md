- Changed: a query of the query history may have no `member_id`: the field is absent until a compute member sent its first
  event of the query.
- Fixed: a query whose records come after the platform ended it keeps the time it ran: a late `Started` fills a missing start,
  and the engine's end record gives the start when the `Started` was lost. A query cancelled in the queue gets none.
- Upgrade: the migration `20261221090000_records_member_null` lets `member_id` be null in `query_live` and `query_history`;
  nothing to do.
