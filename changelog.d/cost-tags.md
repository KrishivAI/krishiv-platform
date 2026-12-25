- Added: an organization admin declares up to 10 cost tag keys with `PUT /api/v1/org/cost-tags`; anyone of the
  organization reads them with `GET`. The usage answer groups by them.
- Internal: the rule that shares a compute's running time among its queries (`krishiv_platform_records::split`),
  and what a record is worth that comes after its hour is final.
- Internal: every 5 minutes the server shares each compute member's running time among its queries, `idle` and
  `not_attributed`, hour by hour (`usage_hours`, `usage_hour_state`), and keeps
  the sums of each day (`usage_day_sums`). The usage answer reads the hours.
- Internal: the records ingest stores how far a compute's event file was read (`ingest_positions.read_through`) and
  which stretches of it were lost (`ingest_gaps`), so that time nobody read is never counted as idle.
- Internal: of the cost tag values that clients send, at most 1,000 a key and month count under their own name
  (`cost_tag_values`); the rest count together. Values set on a compute are always counted by name.
- Internal: a query record that arrives after its hour is final takes its time from that hour's `not_attributed`, as two
  rows that add up to zero in an hour that is still open (`usage_late_records`, housekeeping job `records.usage_late`).
  The server counts those, and the ones that came too late for that, for `krishiv_platform_records_late_total`.
- Internal: usage by the hour is kept 35 days, and its sums by the day 13 months (housekeeping job `records.usage_expire`).
- Added: `GET /api/v1/w/{ws}/usage` answers compute-hours, core-hours and, when every size that ran has a rate, the cost at
  today's rates; `group_by` takes `team` and `tag:<key>`, and each group says its `kind` (`value`, `none`, `other`, `idle`,
  `not_attributed`). Hours are kept 35 days: a range that starts earlier answers `basis: "queries"` without them.
