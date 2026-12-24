- Added: `GET /api/v1/w/{ws}/health` says for every member whether the workspace is healthy, part by part:
  `computes` (running, stopped and failed computes) and `queries` (the last 24 hours of ended queries, the queue wait's
  95th percentile and the most frequent error classes). Queries turn it to `attention` only when 5 % or more of at
  least 20 ended for a cause that is not their own, or when failure diagnosis is behind; wrong SQL does not. A part
  that cannot be read within 500 ms is `unavailable`, never zero. The answer is at most 10 seconds old.
