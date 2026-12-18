- Added: W3C trace context for the API. Every answer opens a `request` span (at any log level but `off`) whose trace id is its support id. A
  caller's `traceparent` and `X-Request-Id` are checked and kept as attributes (`client_trace_id`, `client_span_id`,
  `client_request_id`), never adopted as our ids. The traces of error answers to authenticated requests are marked kept,
  within a budget of 100 a minute per organization; `unauthenticated` and `rate_limited` answers never are.
