- Added: Auto mode's rule for a compute's `concurrency`: half higher (up to `concurrency_max`, else twice the
  compute's own limit) when the slots stay full with queries waiting for five minutes; a quarter lower when queries
  are aborted out of memory or spill throughout. It acts only once the limit is in force; until then each step counts
  `krishiv_platform_auto_held_total{reason="pending"}` and changes nothing.
- Changed: a `PATCH` of a compute's `limits` starts Auto's evidence again, as one of `idle_timeout`, `auto`, `mode`
  or `pinned` does; Auto's `concurrency` step waits until its five-minute window lies wholly after that change.
