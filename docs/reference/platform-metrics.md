# Platform metrics

Written from the registry in `crates/krishiv-platform-telemetry`; do not edit by hand. `platformd` serves them
in Prometheus text at `GET /metrics` on its ops listener; `krishiv-router` has no ops listener and serves none.
A request whose client goes away before the answer is not counted, nor one the forwarded-address rule refuses
(`krishiv_platform_api::forwarded`: it answers before the frame).

| Metric | Kind | Labels | What it measures |
|---|---|---|---|
| `krishiv_platform_http_requests_total` | counter | route, method, code | Requests answered. `route` is the route's template (under a protocol root such as `/iceberg`, the protocol router's template), `unmatched` when the request reached no route (an unknown path, or an answer given before routing); `code` is the error code answered, `ok` when the answer is no error. A protocol's own error answer (the Iceberg REST catalog's) keeps its body, and `code` is the platform code of its status, not the code in that body. |
| `krishiv_platform_http_request_duration_seconds` | histogram | route, method, code | Seconds from a request's arrival to its answer. Labels as for the requests counted. |
| `krishiv_platform_install_authority_renewal_failures_total` | counter | result | Runs of the install authority's renewal that failed; `result` is why (`lock_timeout`, `io`, `unreadable`, `missing`, `mismatch`, `expired`, `not_yet_valid`, `clock`: this machine's clock is over an hour from the database's, `build`, `store`, `record`: renewed, only its record is not written, `internal`). Everything works until the issuing certificates end. |
| `krishiv_platform_install_authority_issuers_not_after_seconds` | gauge |  | When the first of the install authority's certificates this process holds ends, in seconds since the epoch. Renewal starts 30 days before; past it no compute member starts. |
| `krishiv_platform_agents_sessions_ended_after_suspend_total` | counter |  | Engine sessions the platform ended because the agent they ran as, or for, is suspended or removed. Sessions opened with a token from before the suspension; such tokens last 15 minutes at most. |
