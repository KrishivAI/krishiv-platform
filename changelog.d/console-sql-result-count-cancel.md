- Fixed: the SQL editor no longer gives the rows read so far as the result's total. It says, for example, "First 10,000 rows" and
  that there may be more until the last page is read, and gives no count before the first rows are there.
- Fixed: a statement that was cancelled just as it ended shows as cancelled, not as failed with `OPERATION_CANCELED`.
