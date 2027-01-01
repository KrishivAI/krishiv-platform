- Added: the console shows a materialized view's or streaming table's updates on its page in the catalog: whether its
  data is up to date, when and how it was last updated, why it was computed in full, and a button that updates it now.
- Added: the events of a pipeline run and `GET /api/v1/w/{workspace}/datasets/{dataset}/refreshes` carry `reasons` and
  `reason_text`: why the engine computed a dataset in full.
- Upgrade: a migration adds the column `reasons` to `table_refreshes`. It is empty for earlier refreshes; nothing to do.
