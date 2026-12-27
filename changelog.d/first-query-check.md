- Added: the release scan runs `SELECT * FROM samples.tpch.customer LIMIT 10`, the first query of a new person, on the
  default compute of an installed release, through the API (`compute-check.sh`) and typed in the SQL editor in a real
  browser (`first-query-check.sh`).
