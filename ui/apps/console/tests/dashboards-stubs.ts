// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A dashboard with one panel of each form, the list it is in, its run, and the statements the run started.
import { CAPABILITIES, ME, type Overrides } from "./stubs";

export const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
export const SALES = "dsh_01jf0sales";
export const SALES_PAGE = `/w/acme/dashboards/${SALES}`;
export const MEERA = { kind: "person", id: "usr_01jf0meera", name: "Meera Shah" };
/** What the reader may do with an object they manage. */
export const ALL_RIGHTS = ["READ", "WRITE", "MANAGE"];
const AT = "2026-11-28T17:40:00Z";

const summary = (id: string, title: string, created_by: typeof MEERA, updated_at: string) => ({
  id,
  name: title.toLowerCase().replaceAll(" ", "_"),
  title,
  created_by,
  created_at: "2026-11-02T09:00:00Z",
  updated_at,
  version: 3,
  privileges: ALL_RIGHTS,
});
export const MINE = summary(
  "dsh_01jf0load",
  "Nightly load",
  { kind: "person", id: ME.id, name: ME.name },
  "2026-11-27T08:00:00Z",
);
export const DASHBOARDS = { items: [summary(SALES, "Sales", MEERA, "2026-11-28T16:41:00Z"), MINE] };

type Grid = [x: number, y: number, w: number, h: number];
const panel = (id: string, title: string, [x, y, w, h]: Grid, viz: object, source?: object) => ({
  id,
  title,
  grid: { x, y, w, h },
  source: source ?? {
    type: "sql",
    sql: "SELECT * FROM sales.orders WHERE paid_at >= :time_from AND paid_at < :time_to",
  },
  viz,
});

export const DOCUMENT = {
  title: "Sales",
  compute: "bi",
  time_range: "last_7d",
  refresh: "off",
  variables: [
    { name: "region", label: "Region", kind: { type: "list", values: ["EU", "US"] }, default: null },
    { name: "shop", label: "Shop", kind: { type: "query", saved_query: "shops" }, default: null },
  ],
  panels: [
    panel("orders", "Orders", [0, 0, 3, 2], { type: "number", value: "orders" }),
    panel("revenue", "Revenue", [3, 0, 3, 2], { type: "number", value: "revenue" }),
    panel(
      "about",
      "About",
      [6, 0, 6, 2],
      { type: "text", markdown: "Orders are counted when they are **paid**." },
      { type: "none" },
    ),
    panel("by_day", "Orders by day", [0, 2, 8, 5], { type: "line", x: "day", y: ["eu", "us"] }),
    panel("by_region", "Revenue by region", [8, 2, 4, 5], { type: "bar", x: "region", y: ["revenue"] }),
    panel("late", "Late orders", [0, 7, 8, 5], { type: "table" }, { type: "sql", sql: "SELECT * FROM sales.late" }),
    panel("margin", "Margin", [8, 7, 4, 5], { type: "bar", x: "region", y: ["margin"] }),
  ],
};

const RESULTS: Record<string, { columns: [string, string][]; rows: unknown[][] }> = {
  orders: { columns: [["orders", "bigint"]], rows: [["1284"], ["1170"]] },
  revenue: { columns: [["revenue", "decimal(18,2)"]], rows: [["48210.50"], ["51930.00"]] },
  by_day: {
    columns: [
      ["day", "date"],
      ["eu", "bigint"],
      ["us", "bigint"],
    ],
    rows: [
      ["2026-11-22", "96", "71"],
      ["2026-11-23", "104", "66"],
      ["2026-11-24", "131", "82"],
      ["2026-11-25", "127", null],
      ["2026-11-26", "118", "90"],
      ["2026-11-27", "142", "97"],
      ["2026-11-28", "139", "88"],
    ],
  },
  by_region: {
    columns: [
      ["region", "string"],
      ["revenue", "decimal(18,2)"],
    ],
    rows: [
      ["Germany", "18400.00"],
      ["France", "12950.50"],
      ["United States", "9860.00"],
      ["Spain", "7000.00"],
    ],
  },
  late: {
    columns: [
      ["order_id", "bigint"],
      ["customer", "string"],
      ["days_late", "int"],
      ["note", "string"],
    ],
    rows: [
      ["90417", "Brook & Co", 6, null],
      ["90388", "Lindqvist AB", 4, "carrier"],
      ["90102", "Orchard", 2, "stock"],
    ],
  },
};
export const BROKEN = {
  class: "UNRESOLVED_COLUMN.WITH_SUGGESTION",
  message: "A column with name `margin` cannot be resolved. Did you mean `region`?",
};

const statementOf = (id: string, more: object) => ({
  id: `st-${id}`,
  compute: "bi",
  submitted_at: AT,
  finished_at: AT,
  ...more,
});
/** A panel's statement in a state of its own. */
export const panelState = (id: string, more: object): Overrides => ({
  [`GET ${WS}/statements/st-${id}`]: { json: statementOf(id, more) },
});

/** The Sales dashboard, its document changed by `change`; its Margin panel fails. */
export function salesPage(change: object = {}): Overrides {
  const document = { ...DOCUMENT, ...change };
  const verbs = { ...CAPABILITIES.verbs, dashboard: ["CREATE"] };
  const out: Overrides = {
    [`GET ${WS}/me/capabilities`]: { json: { ...CAPABILITIES, verbs, pages: [...CAPABILITIES.pages, "dashboards"] } },
    [`GET ${WS}/dashboards`]: { json: DASHBOARDS },
    [`GET ${WS}/dashboards/${SALES}`]: {
      json: {
        id: SALES,
        name: "sales",
        created_by: MEERA,
        created_at: AT,
        updated_at: AT,
        version: 3,
        privileges: ALL_RIGHTS,
        document,
      },
    },
    [`POST ${WS}/dashboards/${SALES}:run`]: {
      json: {
        version: 3,
        panels: document.panels
          .filter((p) => p.viz && (p.viz as { type: string }).type !== "text")
          .map((p) => ({ panel: p.id, statement_id: `st-${p.id}` })),
      },
    },
    ...panelState("margin", { state: "failed", error: BROKEN }),
  };
  for (const [id, r] of Object.entries(RESULTS)) {
    Object.assign(out, panelState(id, { state: "succeeded", row_count: r.rows.length }));
    out[`GET ${WS}/statements/st-${id}/result`] = {
      json: { columns: r.columns.map(([name, type]) => ({ name, type })), rows: r.rows },
    };
  }
  return out;
}

/** Five saves of the Sales dashboard: the newest by the caller, the third with a note. */
export const VERSIONS = [
  { number: 5, author: { kind: "person", id: ME.id, name: ME.name }, saved_at: AT },
  { number: 4, author: MEERA, saved_at: "2026-11-27T15:12:00Z" },
  { number: 3, author: MEERA, saved_at: "2026-11-20T10:03:00Z", note: "Before the new regions" },
  {
    number: 2,
    author: { kind: "service", id: "svc_01jf0deploy", name: "deploy-bot" },
    saved_at: "2026-11-12T06:00:00Z",
  },
  { number: 1, author: MEERA, saved_at: "2026-11-02T09:00:00Z" },
].map((v) => ({ id: `ver_${v.number}`, ...v }));

const same = (line: number, text: string) => ({ kind: "same", before: line, after: line, text });
/** One change of each kind, with a statement compared line by line. */
export const CHANGES = [
  { path: "/time_range", kind: "changed", before: "last_24h", after: "last_7d" },
  {
    path: "/panels/by_day/source/sql",
    kind: "changed",
    lines: [
      same(4, "FROM sales.orders"),
      { kind: "removed", before: 5, text: "WHERE placed_at > current_date - 1" },
      { kind: "added", after: 5, text: "WHERE placed_at > current_date - 7" },
      { kind: "added", after: 6, text: "  AND state = 'paid'" },
      same(6, "GROUP BY day"),
    ].map((l, i) => (i === 4 ? { ...l, after: 7 } : l)),
  },
  { path: "/panels/margin", kind: "added", after: { id: "margin", title: "Margin", viz: { type: "bar" } } },
  { path: "/variables/country", kind: "removed", before: { name: "country", label: "Country" } },
  { path: "/panels", kind: "moved" },
];

export const HISTORY_PAGE = `${SALES_PAGE}?history=1`;
/** The Sales dashboard with its History. */
export function historyPage(change: object = {}): Overrides {
  return {
    ...salesPage(change),
    [`GET ${WS}/dashboards/${SALES}/versions`]: { json: { items: VERSIONS } },
    [`GET ${WS}/dashboards/${SALES}/diff`]: { json: { from: 4, to: 5, changes: CHANGES } },
  };
}

export const LATE = "sqry_01jf01ate00000000000000000";
const QUERIES = [
  summary(LATE, "Late orders by customer", MEERA, AT),
  summary("sqry_01jf0sh0ps0000000000000000", "Shops", MEERA, AT),
];

/** The Sales dashboard in the editor: two saved queries to choose from, and a run that answers with `late`'s rows. */
export function editPage(change: object = {}): Overrides {
  return {
    ...salesPage(change),
    [`GET ${WS}/saved-queries`]: { json: { items: QUERIES } },
    [`GET ${WS}/saved-queries/${LATE}`]: {
      json: { ...QUERIES[0], document: { version: 1, title: "Late orders by customer", sql: "SELECT * FROM late" } },
    },
    [`POST ${WS}/statements`]: { json: statementOf("late", { state: "queued" }) },
  };
}
