- Internal: `krishiv-dataplane`, the program that serves the notebook relay, with its own limits on connections, on
  the time of an upload and of an answer, and an ops listener. It stops using the ticket keys an hour after it last
  loaded them. It has no storage yet and is not in any image.
- Internal: `krishiv-dataplane` refuses to start when `listen` or `ops_listen` is not a loopback address: both speak
  plain HTTP. A wildcard address and an IPv4-mapped IPv6 address are refused too.
