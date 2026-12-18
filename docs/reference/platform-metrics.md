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
| `krishiv_platform_dashboards_alert_evaluations_total` | counter | result | Evaluations of alerts on saved queries, counted by the copy that recorded them; `result` is the alert's state after it: `ok` (the condition does not hold, or not for long enough yet), `triggered`, `no_data` or `error` (the query failed, or the alert may not run it). One whose alert changed meanwhile is not in it. |
| `krishiv_platform_dashboards_alert_start_delay_seconds` | histogram |  | Seconds from the time an alert was due to the start of its evaluation. The evaluator looks every 10 seconds, so up to 10 is usual. An alert that may not run starts nothing and is not in it. |
| `krishiv_platform_dashboards_alerts_firing` | gauge |  | Alerts of the install that triggered and whose condition no evaluation has seen end. One copy of `platformd` evaluates at a time and reports the whole install's number; a copy that has not evaluated for a minute reports none. During a change of copies two may report it: take the maximum, not the sum. |
