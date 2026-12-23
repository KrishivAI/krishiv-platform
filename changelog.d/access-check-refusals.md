- Internal: `krishiv_platform_access_check_refused_total` counts, by reason, the sessions `platformd` told a compute not to
  open. A missing `RUN`, a token that is not live and a token of another client are also audit records, which name the
  session, the token and the program's certificate fingerprint. An unknown subject and a program that is not allowed
  leave no record, so the counter is where they show.
