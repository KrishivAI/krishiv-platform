# krishiv-platform-dashboards

Layer 3 module crate: saved queries, dashboards, alerts on a query, their version history, query diagnostics hints,
dashboards as code in `krishiv.yaml`, and the Grafana Flight SQL check. No edge to another layer-3 crate.

## Layout
- `src/document.rs`: the dashboard document (`Dashboard`, `Variable`, `Panel`, `GridPos`, `PanelSource`, `Viz`) and
  `Dashboard::validate`, the one check run by save, restore and `krishiv.yaml` import.
- `src/saved_query.rs`: the saved query document (`SavedQuery`, `Parameter`, `ParameterType`) and its `validate`.
- `src/store.rs`: `saved_queries`, `dashboards` and `object_versions` (migration
  `krishiv-platform-store/migrations/20261213170000_dashboards_tables.sql`): `create`, `get`, `save` under
  `If-Match`, soft `delete`, `versions`; generic over the `Document` trait (one impl per kind).
- `tests/document.rs`, `tests/saved_query.rs`: validation and the JSON forms. `tests/store.rs`: the store on a
  real Postgres (`KRISHIV_PLATFORM_TEST_DATABASE_URL`).

## Design

1. **Postgres is the source of truth.** `saved_queries`, `dashboards` and `alerts` tables (`org_id`,
   `workspace_id`, forced row security), each row holding the current document as `jsonb` and its `version` (the
   `ETag`). The API, the version rows and `krishiv.yaml` all use the same document.
2. **Versions.** One `object_versions` row per save (`kind`, `object_id`, `n`, `document`, `author`, `at`, `note`).
   At most one kept version per minute per person: a save within a minute of when that person's last row was
   first written replaces it, when it is still the newest. The minute does not slide (`started_at` stays), and rows
   are stamped with `statement_timestamp()`, after the object's row lock, so `at` never goes backwards.
   Restore writes a new version with the old document, so history only grows. A diff is computed on read: JSON
   paths changed, plus a line diff of any SQL text. Writes take `If-Match`; a stale etag gets 412.
3. **History.** `GET /api/v1/w/{ws}/objects/{id}/history` reads `audit_records` for that object (who, what, when)
   joined to versions where the kind has them. The records module owns `audit_records` and the route; this crate
   writes the `dashboard.*`, `saved_query.*` and `alert.*` records.
4. **Run as the viewer.** `POST …/dashboards/{d}:run` with variable values and a time range starts one statement
   per panel through the statements API as the caller. It needs RUN on the compute; the caller's grants, row
   filters and masks apply. Values bind as typed named parameters (Spark Connect `args`), never spliced into SQL.
   One failing panel leaves the others alone.
5. **Alerts.** An alert is a saved query plus a condition (column, operator, threshold, or "any rows"), a schedule,
   a run-as identity and destinations. Evaluations are statements. States are OK, Triggered, No data and Error.
   `alert_evaluations` keeps the recent results. Firing and resolving are events (`alert.triggered`,
   `alert.resolved`). The tick comes from the jobs scheduler and delivery from the alert destinations; neither is
   rebuilt here.
6. **Diagnostics.** `GET …/queries/{id}/diagnostics` gives rule-based, plain-language hints from the query record
   and profile: a full scan without a filter, spill, skew, a result-cache miss and its reason, a missing table
   statistic. It covers slow successful queries; the rule format is shared with failed-run diagnosis.
7. **Dashboards as code.** `krishiv.yaml` holds `dashboards:`, `queries:` and `alerts:` entries in this document's
   form. Import runs `validate` and saves a version; export writes the current documents.
8. **Grafana.** A guide and a CI test: Grafana's Flight SQL data source reads a table a dashboard reads, with a
   service-principal token. The test pins a Grafana image and uses no Grafana code.

## Pieces (one pull request each, at most about 1,000 counted lines)
1. Model: the dashboard and saved query documents with validation, the tables, versions with `If-Match` (this).
2. Queries: dashboards CRUD and `:run` with typed parameters; `krishiv.yaml` import and export.
3. Alerts: conditions, evaluations, states and events, on the scheduler tick and the alert destinations.
4. History: history, diff and restore; the diagnostics hints.
5. Grafana: the Flight SQL guide and the pinned-image CI test.

## Rules
- Every write validates the full document first; a document that saves is one that runs.
- Names (panels, variables) are `[a-z][a-z0-9_]*`, at most 64 characters; history and alerts refer to them.
