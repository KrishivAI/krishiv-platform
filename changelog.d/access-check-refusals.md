- Internal: `krishiv_platform_access_check_refused_total` counts, by reason, the sessions `platformd` told a compute not to
  open. Refusals other than a missing `RUN` leave no audit record, so this is where they show.
