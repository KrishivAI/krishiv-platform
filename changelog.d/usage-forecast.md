- Added: `GET /api/v1/w/{ws}/usage/forecast` tells a workspace admin what the month will have cost at its end, worked
  out like the forecast of a budget: the median daily cost of the last 7 days, times the days left. It says why when
  there is no amount yet.
