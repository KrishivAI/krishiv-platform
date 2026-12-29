- Added: a statement can be sent with a `query_tag` (`POST /api/v1/w/{ws}/statements`, and the SQL editor's toolbar). The
  query's record shows it, and usage and cost can be grouped by it. Flight SQL, JDBC and dbt clients cannot send one yet.
- Upgrade: one migration adds a nullable column to `console_statements`; it rewrites no rows.
