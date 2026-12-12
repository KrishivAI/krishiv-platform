- Added: `GET /api/v1/w/{ws}/queries` lists a workspace's queries the caller may see (their own, and every query on
  a compute they manage): running and queued ones first, then ended ones, filtered by `person`, `status`,
  `compute`, `source`, `from` and `to`. A query that ends between two pages can appear on both, once running and
  once ended; its `id` is the same on both. `GET /api/v1/w/{ws}/queries/{query_id}` answers one query by the
  engine's id.
- Upgrade: a migration adds the `query_live` table (running and queued queries) and an index on `query_history` by
  query id.
