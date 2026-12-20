- Added: `POST /api/v1/w/{ws}/statements` takes `parameters` (an object binding `:name` markers by name) or the new
  `positional_parameters` (an array binding `?` markers in order); a request with both is `400 invalid_request`
  naming both fields. The engine binds each as a value (Spark Connect `SQL.named_arguments` and
  `pos_arguments`); nothing is spliced into the text. A parameter is a JSON value, or `{"value": ..., "type": "<Spark
  type>"}` with `BOOLEAN`, `INT`, `BIGINT`, `DOUBLE`, `DECIMAL(p, s)`, `STRING`, `DATE` (`YYYY-MM-DD`), `TIMESTAMP`
  (RFC 3339 with an offset), `TIMESTAMP_NTZ` or `ARRAY<type>`. Without a type a string is `STRING`, a boolean
  `BOOLEAN`, an integer `INT` (`BIGINT` beyond 32 bits), any other number `DOUBLE`, `null` a `VOID` null and an array
  of those an `ARRAY` of their common type. A value that does not fit its type, a name that is not
  `[A-Za-z_][A-Za-z0-9_]*`, more than 256 parameters or more than 10,000 values in all is `400 invalid_request`
  naming the parameter, before any row is written. The parameters are part of the request an `Idempotency-Key`
  stands for. A marker without a value is the engine's `UNBOUND_SQL_PARAMETER`.
