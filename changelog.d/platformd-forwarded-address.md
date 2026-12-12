- Added: the public listener records each request's peer address (sign-in records' `client_ip`, the per-peer sign-in
  limit). Behind reverse proxies, set `KRISHIV_PUBLIC_TRUSTED_PROXIES` (and `KRISHIV_PUBLIC_FORWARDED_HEADER`,
  default `x-forwarded-for`): the caller's address is the entry that many from the end of the header, and a request
  with fewer entries is refused (`400`). Off by default: the TCP peer is the address and a forwarded header is ignored. With
  the rule on, `KRISHIV_PUBLIC_TRUSTED_NETWORKS` (required; comma-separated networks such as `10.0.0.0/8`) names
  where the innermost proxy connects from: a request whose TCP peer is in none of them is refused (`400`), so a
  direct caller cannot write its own address. An IPv4-mapped address (`::ffff:a.b.c.d`) is read as its IPv4 address.
