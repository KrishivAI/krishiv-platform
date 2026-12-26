- Added: a job run shows what it cost. `GET /w/{ws}/runs` and `GET /w/{ws}/runs/{run}` answer `cost`, the run's share of the
  usage hours at the operator's rates.
- Upgrade: two indexes are built concurrently, on `usage_hours` and `computes`, so a run's hours are found quickly.
