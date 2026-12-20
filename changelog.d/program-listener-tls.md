- Internal: the install authority issues the program listener's server leaf and program client leaves
  (`spiffe://<install>/<program>/<role>`), refuses a member leaf named like the listener, and the program-internal
  routes can prove a program by its client certificate. `platformd` serves them over TLS 1.3 on
  `KRISHIV_LISTEN_PROGRAMS_TLS` (names `KRISHIV_LISTEN_PROGRAMS_TLS_NAMES`) and writes the install root's PEM to
  `KRISHIV_INSTALL_ROOT_FILE` for the router, whose TLS client trusts that root alone.
