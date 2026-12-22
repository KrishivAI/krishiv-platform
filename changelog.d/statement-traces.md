- Changed: A statement run through the platform (the SQL editor, the API, an agent's tool) continues its request's trace
  in the engine: the engine's `trace_id` of the query is the support id (`X-Request-Id`) of the request that started it.
