- Added: `POST /api/v1/w/{ws}/dashboards/{dashboard}:run` takes a `version`: when another version of the dashboard is stored,
  nothing starts and the answer is `412`. Home uses it for its charts.
