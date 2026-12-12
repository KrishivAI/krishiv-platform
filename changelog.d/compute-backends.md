- Internal: the compute backend interface and its conformance suite; the `registered` compute's health state and
  refusals; the `local` backend in its form without a delegated cgroup (members are `krishiv server` processes of
  `platformd`; size limits not enforced, members do not outlive `platformd`).
- Internal: the compute manager's reconcile store: one fenced claim per compute (`compute_claims`, workspace row
  security), the loop's cross-organization writes of members, intervals, events and the compute's stop, each under
  the compute's own settings.
