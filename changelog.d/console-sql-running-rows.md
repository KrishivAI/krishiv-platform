- Changed: the SQL editor shows the rows of a statement while it still runs, reads on as you scroll, and keeps the rows
  it has read when the statement is cancelled or the compute no longer holds the next ones.
- Changed: a statement that waits for a compute that failed says so, with the reason, in place of "Waiting" or "Starting".
- Fixed: a part of the catalog pane that cannot be read shows its whole message and support id.
- Removed: the SQL editor's result download, which was refused for every result.
