- Internal: `krishiv-router` limits (the router is not shipped yet): at most 4,096 connections without a hello per
  copy and 128 per source, past which a connection closes unread (`hello_cap_copy`, `hello_cap_source`); the health
  address serves 64 connections at a time, one request each, 5 seconds at most. The wake and hold limits of the
  router and of the wake route count an IPv6 `/64` as one source.
