- Changed: `platformd serve` answers the Iceberg REST catalog (`/iceberg`) inside the API frame: its answers carry
  `X-Request-Id` and `Cache-Control: no-store`, it gets the authentication layer, and an error the frame makes for
  it (the deadline, a path or method no route takes) is written in the Iceberg specification's error body. The
  Iceberg root keeps its own request deadline (120 s, the sum of a commit's own time limits and a margin, so a commit
  reaches its definite answer before the frame cuts it off) and its 2 MiB body limit (the API's is 1 MiB). The
  Iceberg root takes a bearer credential only: a cookie is ignored there.
- Changed: an Iceberg request without a caller is answered `401` before its body is read, and every Iceberg answer
  names one support id in `X-Request-Id`, the error body, the logs and the commit log (the frame's).
