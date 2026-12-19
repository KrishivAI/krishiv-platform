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
| `krishiv_platform_admission_start_slots` | gauge |  | How many computes of the install may start at once now (the limit follows how long starts take). One number for the install, read from the database at the scrape: every `platformd` process shows the same, so do not add them up. Absent when the read failed. |
| `krishiv_platform_admission_starts_queued` | gauge |  | Computes of the install whose start waits for a slot, those whose place is kept for a client that may come back among them. Read as `krishiv_platform_admission_start_slots` is. |
| `krishiv_platform_admission_wait_seconds` | histogram | class | Seconds from the request of a compute's start to its slot, for the starts this process gave one; a start that got none is not in it. `class` is `restore` (a compute that was running), `interactive`, `job` or `warm`. |
| `krishiv_platform_admission_refused_total` | counter | class, reason | Starts this process refused because the queue of starts was full. `class` as for the wait; `reason` is `over_share` (the workspace or the organization has its part of the queue) or `degraded` (the whole install is the cause). A start that was in the queue and lost its place to another one is not in it. |
| `krishiv_platform_auto_decisions_total` | counter | knob, reason | Changes this process's Auto loop made to a compute's field. `knob` is `idle_timeout` or `concurrency`; `reason` is `idle_unused` (three idle stops no one came back after: shorter), `idle_returned` (someone came back soon after one: longer), `install_max` (Auto's value was above a lowered install maximum), `queue_wait`, `spill` or `oom`. Each is a row of the compute's decisions. |
| `krishiv_platform_auto_step_errors_total` | counter |  | Steps of this process's Auto loop that failed for one compute (logged as `auto_step_failed` with the compute); the other computes' steps go on, and the compute's next step is a minute later. |
