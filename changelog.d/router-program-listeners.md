- Added: with `KRISHIV_ROUTER_DOMAIN` set, platformd's program-internal listeners serve krishiv-router's table stream
  and wake call; `KRISHIV_PROGRAMS_ROUTER_UID` names the router's user on the unix socket.
- Changed: the data plane refuses a `listen` or `ops_listen` address that is not loopback.
