- Internal: the install authority can issue the data plane's own program certificate
  (`spiffe://<install>/krishiv-dataplane/<role>`), and with `KRISHIV_COMPUTES_LOCAL_ENGINE_ACCESS_CHECK=true` the
  members of the `local` backend are configured to ask `platformd` before they open a session. It is off by default: it
  needs an engine with both parts of the session-open check, `KRISHIV_COMPUTES_LOCAL_ENGINE` and
  `KRISHIV_LISTEN_COMPUTE_INTERNAL`; without either of the two `platformd` refuses to start. A change
  applies to members started from then on: a running member keeps the setting it started with until its compute is
  restarted, so restart the running computes after you turn it on.
