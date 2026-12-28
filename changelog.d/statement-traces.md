- Changed: A statement run through the platform (the SQL editor, the API, an agent's tool) continues its request's trace
  in the engine: the engine's `trace_id` of the query is the support id (`X-Request-Id`) of the request that started it.
  Later calls to the engine for the statement (its state, its result, a cancel) carry the trace of their own request.
  Calls to the router and to the catalog carry no trace yet, and neither do the calls `platformd` makes on its own,
  such as keep-alive and release.
