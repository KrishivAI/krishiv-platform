# Platform metrics

Written from the registry in `crates/krishiv-platform-telemetry`; do not edit by hand. `platformd` serves them
in Prometheus text at `GET /metrics` on its ops listener, and `krishiv-dataplane` those of its own requests;
`krishiv-router` has no ops listener and serves none.
A request whose client goes away before the answer is not counted, nor one the forwarded-address rule refuses
(`krishiv_platform_api::forwarded`: it answers before the frame).

| Metric | Kind | Labels | What it measures |
|---|---|---|---|
| `krishiv_platform_http_requests_total` | counter | route, method, code | Requests answered. `route` is the route's template (under a protocol root such as `/iceberg`, the protocol router's template), `unmatched` when the request reached no route (an unknown path, or an answer given before routing); `code` is the error code answered, `ok` when the answer is no error. A protocol's own error answer (the Iceberg REST catalog's) keeps its body, and `code` is the platform code of its status, not the code in that body. |
| `krishiv_platform_http_request_duration_seconds` | histogram | route, method, code | Seconds from a request's arrival to its answer. Labels as for the requests counted. |
| `krishiv_platform_install_authority_renewal_failures_total` | counter | result | Runs of the install authority's renewal that failed; `result` is why (`lock_timeout`, `io`, `unreadable`, `missing`, `mismatch`, `expired`, `not_yet_valid`, `clock`: this machine's clock is over an hour from the database's, `build`, `store`, `record`: renewed, only its record is not written, `internal`). Everything works until the issuing certificates end. |
| `krishiv_platform_install_authority_issuers_not_after_seconds` | gauge |  | When the first of the install authority's certificates this process holds ends, in seconds since the epoch. Renewal starts 30 days before; past it no compute member starts. |
| `krishiv_platform_sandbox_active_sandboxes` | gauge | profile, backend | Sandboxes that are starting, running or stopping, by profile (`session`, `task`) and backend. Counted from the database on every sweep, so every server shows the same number: take the maximum, not the sum. |
| `krishiv_platform_sandbox_start_duration_seconds` | histogram | profile, path | Seconds from the request for a sandbox to its being ready for commands. `path` is `cold` when the sandbox was made for the request. A sandbox that never got ready is not in it. |
| `krishiv_platform_sandbox_stops_total` | counter | reason | Sandboxes destroyed, by why they stopped (`idle`, `lifetime`, `deadline`, `lease`, `owner`, `admin`, `backend_lost`; `failed` for one that did not start or broke, `ended` for one whose code ended by itself). |
| `krishiv_platform_sandbox_orphans_total` | counter |  | Sandboxes the sweep found on a backend with no row of their own, and destroyed. Above 0, something made a sandbox and lost it: look at the log line of the sweep. |
