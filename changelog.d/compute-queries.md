- Added: `GET /api/v1/w/{ws}/computes/{compute}/queries` lists the queries running or queued on a compute, from any client,
  and `POST /api/v1/w/{ws}/computes/{compute}/sessions/{session}/queries/{query}:cancel` cancels one. `RUN` on the
  compute covers the caller's own queries, `MANAGE` everybody's. Each cancel is an audit record.
