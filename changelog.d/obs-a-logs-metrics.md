- Added: the log format of the platform's programs: JSON lines with a closed list of field names, a wrapper that logs content as its kind and length only, and `cargo xtask log-calls`, which fails a log call with another field or a formatted message.
- Changed: the API's server-failure line goes through that log, and its cause holds no database or parser text. A log field's text that is not an id, an
  enum or one of the platform's own forms is written as its length only.
- Added: the count and duration of every API answer by route, method and error code, served at the ops listener's `GET /metrics`, and the metrics reference.
- Changed: `platformd serve` writes its server-failure lines as JSON lines of that format on standard error.
