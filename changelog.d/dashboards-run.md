- Added: `POST /api/v1/w/{ws}/dashboards/{dashboard}:run` starts a dashboard's panels as the caller, one statement each, on the
  dashboard's compute. The values of its variables and its time range (`:time_from`, `:time_to`) are bound as typed
  parameters, never put into a statement's text. A panel that cannot start says why and leaves the others alone.
