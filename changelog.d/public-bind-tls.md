- Changed: `platformd serve` refuses to start when `KRISHIV_LISTEN_PUBLIC` or `KRISHIV_LISTEN_OPS` is not a loopback
  address (`127.0.0.0/8`, `::1`; reason `public_bind_needs_tls`): both listeners speak plain HTTP and no TLS
  certificate is configured. A wildcard (`0.0.0.0`, `::`) is refused too, and an IPv4-mapped address
  (`::ffff:127.0.0.1`) always (`listen_mapped_address`). The compose install keeps binding its container address
  through `KRISHIV_PLATFORMD_CONTAINER_PUBLISHED_ON_LOOPBACK=1` (its ports are published on the host's loopback
  only); `serve` logs a warning naming the variable at every such start.
- Changed: a listen address that is not an IP address and port (a host name such as `localhost:8470`) is refused with
  the reason word `listen_not_ip`, by `platformd serve` and by its ops probe.
