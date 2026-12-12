- Internal: the relay gives positions to the query history and audit record rows, one sequence a table.
- Upgrade: the migration adds four sequences and an index on each record table's rows without a position, and lowers
  the autovacuum thresholds of their day partitions, and lets the position role read their partition columns; nothing
  to do.
