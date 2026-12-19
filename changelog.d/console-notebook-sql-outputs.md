- Added: the notebook page keeps the result of a SQL cell and shows it when the notebook opens. A result from an
  earlier version of the cell says so, and the page says when a result could not be kept. `USE`, `SET` and temporary
  views last for one SQL cell; the page says so and points to `spark.sql` in a Python cell. When Run all stops at a
  Python cell because the notebook has no session, the page says so.
