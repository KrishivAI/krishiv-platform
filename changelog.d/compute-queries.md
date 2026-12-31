- Added: `GET /api/v1/w/{ws}/computes/{compute}/queries` lists the queries running or queued on a compute, from any client,
  and `POST /api/v1/w/{ws}/computes/{compute}/sessions/{session}/queries/{query}:cancel` cancels one. `RUN` on the
  compute covers the caller's own queries, `MANAGE` everybody's. The text is shown without its literal values. Each
  cancel is an audit record.
- Fixed: closing someone else's engine session without `MANAGE` leaves a denied audit record, and a page token of
  another list is refused with `400` on a compute's sessions instead of `500`.
