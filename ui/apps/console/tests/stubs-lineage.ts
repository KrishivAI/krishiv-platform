// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The lineage of `main.sales.order` in `acme`, for the API stub: two sources (one through objects the reader cannot
// see), a chain of three to its right, a dropped view and a query that writes the table from itself. Copies come only when asked.
import type { components } from "../src/lib/api/schema.gen";
import { lookedUp, OBJECT_ORDER, type Overrides } from "./stubs";
import { TABLE_HEALTH } from "./table-health";
import { TABLE_HISTORY } from "./table-history";

type Graph = components["schemas"]["LineageGraphAnswer"];
type Impact = components["schemas"]["LineageImpactAnswer"];
type UsedBy = components["schemas"]["LineageUsedByAnswer"];
type Node = components["schemas"]["LineageGraphNode"];

export const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
export const LINEAGE_PATH = "/w/acme/catalog/main/sales/order?tab=lineage";

const node = (id: string, kind: string, name: string, more: Partial<Node> = {}): Node => ({
  id: `${kind === "volume" ? "volume" : "table"}:${id}`,
  kind,
  name,
  branch_id: null,
  dropped: false,
  ...more,
});
const edge = (source: Node, target: Node) => ({ source: source.id, target: target.id });
const RAW = node("tbl_raw", "table", "main.raw.raw_orders");
const FILES = node("vol_files", "volume", "main.landing.files");
const ORDER = node("tbl_order", "table", "main.sales.order");
const DAILY = node("tbl_daily", "table", "main.sales.daily_revenue");
const TOP = node("tbl_top", "table", "main.sales.top_customers");
const RETURNS = node("tbl_returns", "table", "main.sales.daily_returns");
const REVENUE = node("view_revenue", "view", "main.sales.v_revenue");
const COPY = node("tbl_copy", "table", "main.sales.order_backup");
const OLD = node("view_old", "view", "main.sales.v_old", { dropped: true });
const FURTHER = node("tbl_board", "table", "main.finance.board_report");

const COVERAGE: Graph["coverage"] = [
  { source: "engine", since: "2026-12-01T00:00:00Z" },
  { source: "view", since: "2026-12-05T00:00:00Z" },
];

export const GRAPH: Graph = {
  nodes: [RAW, FILES, ORDER, DAILY, TOP, RETURNS, REVENUE, OLD],
  edges: [
    edge(RAW, ORDER),
    edge(ORDER, ORDER),
    edge(ORDER, DAILY),
    edge(ORDER, RETURNS),
    edge(ORDER, OLD),
    edge(DAILY, REVENUE),
    edge(REVENUE, TOP),
  ],
  through_hidden: [edge(FILES, ORDER)],
  truncated: false,
  coverage: COVERAGE,
};

/** The same when copies are asked for. */
export const WITH_COPIES: Graph = {
  ...GRAPH,
  nodes: [...GRAPH.nodes, COPY],
  edges: [...GRAPH.edges, edge(ORDER, COPY)],
};

/** The same table on a branch, which has the name of the main line. */
export const BRANCHED: Graph = {
  ...GRAPH,
  nodes: [ORDER, DAILY, { ...DAILY, id: `${DAILY.id}@br_feature1`, branch_id: "br_feature1" }],
  edges: [edge(ORDER, DAILY), { source: ORDER.id, target: `${DAILY.id}@br_feature1` }],
  through_hidden: [],
};

/** One step down only, a picture that fits a tablet: a wider one scrolls inside its own box, which the layout check would
 * call off-screen. */
export const NARROW: Graph = {
  ...GRAPH,
  nodes: [ORDER, DAILY, RETURNS, OLD],
  edges: [edge(ORDER, ORDER), edge(ORDER, DAILY), edge(ORDER, OLD)],
  through_hidden: [edge(ORDER, RETURNS)],
};

/** What one step more from `top_customers` answers. */
export const STEP: Graph = {
  ...GRAPH,
  nodes: [TOP, FURTHER],
  edges: [edge(TOP, FURTHER)],
  through_hidden: [],
};

export const NOTHING: Graph = { ...GRAPH, nodes: [ORDER], edges: [], through_hidden: [] };

export const IMPACT: Impact = {
  groups: [
    { kind: "table", nodes: [DAILY, TOP] },
    { kind: "view", nodes: [REVENUE] },
  ],
  notice: "There may be effects on objects you cannot see.",
  truncated: false,
  coverage: COVERAGE,
};
export const NO_IMPACT: Impact = { ...IMPACT, groups: [] };

export const USED_BY: UsedBy = {
  items: [
    {
      kind: "view",
      id: "view_board",
      name: "main.finance.v_board",
      part: null,
      access: "read",
      analysed_at: "2026-12-05T09:00:00Z",
    },
    {
      kind: "materialized_view",
      id: "view_weekly",
      name: "main.finance.weekly_orders",
      part: null,
      access: "read",
      analysed_at: "2026-12-03T09:00:00Z",
    },
  ],
  next_page_token: null,
  notice: "There may be effects on objects you cannot see.",
  coverage: {
    not_recorded: ["saved queries", "dashboards", "jobs", "single queries", "Python tasks", "outside clients"],
    incomplete: [],
    incomplete_total: 0,
  },
};
/** No use, with one definition that could not be read whole and more than the answer names. */
export const NO_USE: UsedBy = {
  ...USED_BY,
  items: [],
  coverage: {
    ...USED_BY.coverage,
    incomplete: [{ kind: "view", id: "view_broken", name: "main.finance.v_broken" }],
    incomplete_total: 3,
  },
};

export const lineagePage = (graph: Graph = GRAPH, impact: Impact = IMPACT, usedBy: UsedBy = USED_BY): Overrides => ({
  ...lookedUp("tbl_order", "table", "main.sales.order"),
  ...TABLE_HISTORY,
  ...TABLE_HEALTH,
  [`GET ${API}/objects/tbl_order`]: { json: OBJECT_ORDER },
  [`GET ${API}/lineage/graph`]: { json: graph },
  [`GET ${API}/lineage/impact`]: { json: impact },
  [`GET ${API}/lineage/used-by`]: { json: usedBy },
});
