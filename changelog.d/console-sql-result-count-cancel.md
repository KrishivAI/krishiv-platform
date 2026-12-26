- Fixed: the SQL editor no longer gives the rows read so far as the result's total. It says, for example, "First 10,000 rows" and
  that there may be more until the last page is read, and gives no count before the first rows are there.
- Fixed: a statement that was cancelled just as it ended shows as cancelled, not as failed with `OPERATION_CANCELED`.
- Fixed: a statement an agent ran through MCP that had already ended when its result was cut off is recorded with the outcome it had,
  no longer always as succeeded.
- Fixed: "Load sample data" shows only to people who may load it; Home and the setup page tell others whom to ask. "New job" on the
  Jobs page shows only to people who may create a job, and not in a release that cannot run one.
