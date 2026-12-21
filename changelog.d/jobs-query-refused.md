- Changed: a job's SQL statement that the engine failed ends its live query in the same step, not at the next sweep.
  An engine event that comes later still gives the query its engine end.
