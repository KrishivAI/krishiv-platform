- Added: a pipeline with an `AUTO CDC` table of type 1 or 2 can be deployed when the engine of its compute says that it
  can run it. The table's page names the type, the keys, the order and the columns that the engine fills for itself
  (`auto_cdc` in the answer of `datasets/{name}/state`).
- Upgrade: two migrations add columns to `objects` and `pipeline_datasets`, and a row policy on `objects` that hides the
  second table which the engine keeps for an `AUTO CDC` table. They need nothing from you.
