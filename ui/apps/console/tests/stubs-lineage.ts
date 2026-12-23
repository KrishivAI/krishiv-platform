// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The lineage of `main.sales.order` in `acme`, for the API stub: two sources (one through objects the reader cannot
// see), a chain of three to its right, a copy, a dropped view and a query that writes the table from itself.
import type { components } from "../src/lib/api/schema.gen";
import { lookedUp, OBJECT_ORDER, type Overrides } from "./stubs";

type Graph = components["schemas"]["LineageGraph"];
type Impact = components["schemas"]["LineageImpact"];
type Node = components["schemas"]["LineageNode"];

export const API = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
export const LINEAGE_PATH = "/w/acme/catalog/main/sales/order?tab=lineage";

const node = (id: string, kind: string, full_name: string, more: Partial<Node> = {}): Node => ({
  id,
  kind,
  name: full_name,
  full_name,
  ...more,
});
const RAW = node("tbl_raw", "table", "main.raw.raw_orders");
const FILES: Node = { id: "out_files", kind: "path", name: "s3://acme-landing/orders/" };
const ORDER = node("tbl_order", "table", "main.sales.order");
const DAILY = node("tbl_daily", "table", "main.sales.daily_revenue");
const TOP = node("tbl_top", "table", "main.sales.top_customers");
const RETURNS = node("tbl_returns", "table", "main.sales.daily_returns", { incomplete: true });
const REVENUE = node("view_revenue", "view", "main.sales.v_revenue");
const COPY = node("tbl_copy", "table", "main.sales.order_backup", { copy: true });
const OLD = node("view_old", "view", "main.sales.v_old", { dropped: true });
const FURTHER = node("tbl_board", "table", "main.finance.board_report");

const SEEN = "2026-12-14T06:10:00Z";
const COVERAGE: Graph["coverage"] = [
  { source: "engine", since: "2026-12-01T00:00:00Z" },
  { source: "view", since: "2026-12-05T00:00:00Z" },
];

export const GRAPH: Graph = {
  focus: "tbl_order",
  nodes: [RAW, FILES, ORDER, DAILY, TOP, RETURNS, REVENUE, COPY, OLD],
  edges: [
    {
      from: "tbl_raw",
      to: "tbl_order",
      through_hidden: false,
      kind: "query",
      last_seen_at: SEEN,
      last_principal: "asha@example.com",
      job_id: "job_nightly",
      job_run_id: "run_1",
    },
    { from: "out_files", to: "tbl_order", through_hidden: true },
    {
      from: "tbl_order",
      to: "tbl_order",
      through_hidden: false,
      kind: "query",
      last_seen_at: SEEN,
      last_principal: "asha@example.com",
      query_id: "q_7f3a91",
    },
    {
      from: "tbl_order",
      to: "tbl_daily",
      through_hidden: false,
      kind: "pipeline",
      last_seen_at: SEEN,
      last_principal: "loader",
      pipeline_id: "ppl_daily",
    },
    { from: "tbl_order", to: "tbl_returns", through_hidden: false, kind: "query", last_seen_at: SEEN },
    { from: "tbl_order", to: "tbl_copy", through_hidden: false, kind: "query", last_seen_at: SEEN },
    { from: "tbl_order", to: "view_old", through_hidden: false, kind: "view", last_seen_at: SEEN },
    { from: "tbl_daily", to: "view_revenue", through_hidden: false, kind: "view", last_seen_at: SEEN },
    { from: "view_revenue", to: "tbl_top", through_hidden: false, kind: "query", last_seen_at: SEEN },
  ],
  truncated: false,
  coverage: COVERAGE,
};

/** One step down only, a picture that fits a tablet: a wider one scrolls inside its own box, which the layout check would
 * call off-screen. */
export const NARROW: Graph = {
  ...GRAPH,
  nodes: [ORDER, DAILY, RETURNS, COPY, OLD],
  edges: [
    ...GRAPH.edges.filter((e) => e.from === "tbl_order" && e.to !== "tbl_returns"),
    { from: "tbl_order", to: "tbl_returns", through_hidden: true },
  ],
};

/** What one step more from `top_customers` answers. */
export const STEP: Graph = {
  focus: "tbl_top",
  nodes: [TOP, FURTHER],
  edges: [{ from: "tbl_top", to: "tbl_board", through_hidden: false, kind: "query", last_seen_at: SEEN }],
  truncated: false,
  coverage: COVERAGE,
};

export const NOTHING: Graph = { focus: "tbl_order", nodes: [ORDER], edges: [], truncated: false, coverage: COVERAGE };

export const IMPACT: Impact = {
  groups: [
    { kind: "table", items: [DAILY, TOP] },
    { kind: "view", items: [REVENUE] },
    { kind: "job", items: [{ id: "job_nightly", kind: "job", name: "nightly-orders" }] },
  ],
  truncated: false,
  coverage: COVERAGE,
};
export const NO_IMPACT: Impact = { groups: [], truncated: false, coverage: COVERAGE };

export const lineagePage = (graph: Graph = GRAPH, impact: Impact = IMPACT): Overrides => ({
  ...lookedUp("tbl_order", "table", "main.sales.order"),
  [`GET ${API}/objects/tbl_order`]: { json: OBJECT_ORDER },
  [`GET ${API}/lineage/graph`]: { json: graph },
  [`GET ${API}/lineage/impact`]: { json: impact },
});
