// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Alerts in each state, one with its evaluations, and the saved query it runs a copy of.
import { MEERA, WS } from "./dashboards-stubs";
import { CAPABILITIES, ME, OBJECT_ORDER, type Overrides } from "./stubs";

export { WS };
export const LATE = "alr_01jf0late";
export const LATE_PAGE = `/w/acme/alerts/${LATE}`;
export const QUERY = "sqry_01jf01ate00000000000000000";
const MINE = { kind: "person", id: ME.id, name: ME.name };

export const DOCUMENT = {
  version: 1,
  title: "Late orders",
  saved_query: "late_orders_by_customer",
  parameters: { region: "EU" },
  condition: { type: "threshold", column: "late", reduce: "max", operator: "gt", threshold: 100 },
  every_minutes: 5,
  for_seconds: 600,
  on_no_data: "no_data",
  panel: { dashboard: "sales", panel: "late" },
};

/** An alert as the server holds it: on, triggered, run with the caller's rights. */
export const held = (change: object = {}) => ({
  id: LATE,
  name: "late_orders",
  document: DOCUMENT,
  enabled: true,
  state: "triggered",
  state_since: "2026-11-28T16:20:00Z",
  last_evaluated_at: "2026-11-28T17:40:00Z",
  run_as: MINE,
  query_changed: false,
  saved_query_version: 2,
  created_by: MINE,
  created_at: "2026-11-02T09:00:00Z",
  updated_at: "2026-11-27T09:00:00Z",
  version: 3,
  privileges: ["READ", "WRITE", "MANAGE"],
  ...change,
});

const other = (id: string, title: string, change: object) =>
  held({ id, name: id, document: { ...DOCUMENT, title }, created_by: MEERA, run_as: MEERA, ...change });
export const ALERTS = [
  held(),
  other("alr_2", "Empty shops", { state: "ok" }),
  other("alr_3", "Refunds above the limit", { state: "error" }),
  other("alr_4", "No orders from a shop", { state: "no_data" }),
  other("alr_5", "New customers", { state: "pending", last_evaluated_at: null }),
  other("alr_6", "Stock below ten", { state: "ok", enabled: false }),
];

const START = Date.parse("2026-11-28T17:40:00Z");
const STATES = ["triggered", "triggered", "ok", "error", "no_data"] as const;
/** Twenty evaluations five minutes apart, newest first; the first five are of each kind. */
export const EVALUATIONS = Array.from({ length: 20 }, (_, i) => {
  const state = STATES[i] ?? "ok";
  const started = START - i * 300_000;
  return {
    id: `aev_${i}`,
    state,
    alert_version: 3,
    started_at: new Date(started).toISOString(),
    ended_at: new Date(started + 1_400).toISOString(),
    ...(state === "error"
      ? { error_class: "KRISHIV_ALERT_COLUMN_NOT_FOUND" }
      : state === "no_data"
        ? {}
        : { observed: state === "ok" ? 42 : 120 + i }),
    statement_id: `st-${i}`,
  };
});

const OLD_SQL = "SELECT customer, count(*) AS late\nFROM sales.orders\nWHERE region = :region\nGROUP BY customer";
const NEW_SQL = OLD_SQL.replace("GROUP BY", "  AND state <> 'cancelled'\nGROUP BY");
const parameters = [{ name: "region", type: "STRING", default: "US" }];
export const query = (number: number) => ({
  id: QUERY,
  name: "late_orders_by_customer",
  title: "Late orders by customer",
  created_by: MEERA,
  created_at: "2026-11-02T09:00:00Z",
  updated_at: "2026-11-27T09:00:00Z",
  version: number,
});
export const text = (number: number) => ({
  version: 1,
  title: "Late orders by customer",
  sql: number > 2 ? NEW_SQL : OLD_SQL,
  compute: "etl-m",
  parameters,
});

const finding = (id: number, change: object) => ({
  id,
  kind: "table_late",
  fired_at: "2026-11-28T15:10:00Z",
  resolved_at: null,
  rule_id: "tbl_order",
  rule_name: "Late",
  subject_kind: "table",
  subject_id: "tbl_order",
  subject_hidden: false,
  figures: { last_commit_at: "2026-11-28T12:10:00Z", median_interval_seconds: 3600, late_after_seconds: 10_800 },
  ...change,
});
const parcels = { rule_id: "tbl_parcels", subject_id: "tbl_parcels" };
/** What the workspace's rules found, newest first: on tables, on one the caller may not see, and an alert's own. */
export const EVENTS = [
  finding(5, {}),
  finding(4, {
    ...parcels,
    kind: "table_volume_drop",
    rule_name: "Volume drop",
    fired_at: "2026-11-28T09:30:00Z",
    figures: { operations: ["overwrite"], rows_before: 48_200, rows_after: 1_150 },
  }),
  finding(3, { rule_id: LATE, rule_name: "late_orders", kind: "alert", subject_kind: "alert", subject_id: LATE }),
  finding(2, {
    rule_id: undefined,
    rule_name: undefined,
    subject_id: undefined,
    subject_hidden: true,
    figures: undefined,
    fired_at: "2026-11-27T10:00:00Z",
  }),
  finding(1, {
    ...parcels,
    kind: "table_small_load",
    rule_name: "Small load",
    fired_at: "2026-11-27T08:00:00Z",
    resolved_at: "2026-11-27T09:00:00Z",
    figures: { appended_rows: 12, median_appended_rows: 2_000 },
  }),
];

/** The alert pages: the list, one alert (with `change` applied), its evaluations, and its saved query at `at`. */
export function alertPages(change: object = {}, at = 2): Overrides {
  const verbs = { ...CAPABILITIES.verbs, alert: ["CREATE"] };
  const version = (number: number) => ({
    json: { id: `ver_${number}`, number, author: MEERA, saved_at: "2026-11-20T09:00:00Z", document: text(number) },
  });
  return {
    [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, verbs, pages: [...CAPABILITIES.pages, "alerts"] } },
    [`GET ${WS}/alerts`]: { json: { items: ALERTS } },
    [`GET ${WS}/alert-events`]: { json: { items: EVENTS } },
    [`GET ${WS}/objects/tbl_parcels`]: {
      json: { ...OBJECT_ORDER, id: "tbl_parcels", name: "parcels", full_name: "main.sales.parcels" },
    },
    [`GET ${WS}/alerts/${LATE}`]: { json: held(change) },
    [`GET ${WS}/alerts/${LATE}/evaluations`]: { json: { items: EVALUATIONS } },
    [`GET ${WS}/saved-queries`]: { json: { items: [query(at)] } },
    [`GET ${WS}/saved-queries/${QUERY}`]: { json: { ...query(at), document: text(at) } },
    [`GET ${WS}/saved-queries/${QUERY}/versions/2`]: version(2),
    [`GET ${WS}/saved-queries/${QUERY}/versions/3`]: version(3),
  };
}
