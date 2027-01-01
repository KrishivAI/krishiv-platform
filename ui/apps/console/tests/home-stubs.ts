// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Home on a normal day (an alert that fires, a failed run, requests to decide, recent work, two charts and queries that
// run), on the first day before there is a table, and for a person who can open no data.
import { ALERTS } from "./alerts-stubs";
import { MINE, salesPage } from "./dashboards-stubs";
import {
  ACCESS_REQUESTS_PAGE,
  CAPABILITIES,
  CATALOGS,
  fullRun,
  HOME,
  JOB_RUNS,
  type Overrides,
  queryList,
  queryRow,
  WORKSPACE,
} from "./stubs";

const at = (path: string) => `GET /api/v1/w/${WORKSPACE.id}/${path}`;

const QUERIES = [
  queryRow({
    query_id: "q_h1",
    state: "running",
    compute_name: "default",
    statement_id: "stmt_h1",
    statement_text: "SELECT region, percentile(temp_c, 0.95) FROM samples.fleet.readings GROUP BY region",
    submitted_at: "2026-11-28T17:38:40Z",
    started_at: "2026-11-28T17:38:41Z",
  }),
  queryRow({
    query_id: "q_h2",
    state: "queued",
    compute_name: "etl-m",
    statement_id: "stmt_h2",
    statement_text: "SELECT count(*) FROM main.ops.daily_device_stats",
    submitted_at: "2026-11-28T17:40:40Z",
  }),
  queryRow({
    query_id: "q_h3",
    state: "finished",
    statement_id: "stmt_h3",
    statement_text: "-- Which devices reported late yesterday?\nSELECT d.device_id FROM samples.fleet.readings r",
    submitted_at: "2026-11-28T17:20:00Z",
    ended_at: "2026-11-28T17:20:02Z",
  }),
  queryRow({
    query_id: "q_h4",
    state: "finished",
    statement_id: "stmt_h4",
    statement_text:
      "SELECT o.orderpriority, count(*) FROM samples.orders_10gb.orders o JOIN samples.orders_10gb.lineitem l USING (orderkey) GROUP BY 1",
    submitted_at: "2026-11-28T14:05:00Z",
    ended_at: "2026-11-28T14:05:09Z",
  }),
];

const RUNS = [
  fullRun(300, "running", {
    job_id: "job_orders_rollup",
    job_name: "orders_rollup",
    started_at: "2026-11-28T17:33:00Z",
    ended_at: null,
  }),
  ...JOB_RUNS.items,
];

export const BUSY_HOME: Overrides = {
  ...salesPage({ compute: null }),
  ...ACCESS_REQUESTS_PAGE,
  [at(`dashboards/${MINE.id}`)]: { json: { ...MINE, version: 1, document: { title: MINE.name, panels: [] } } },
  [at("home")]: {
    json: {
      ...HOME,
      recent: [
        { kind: "query", id: "stmt_h1", state: "running", at: "2026-11-28T17:38:40Z" },
        { kind: "query", id: "stmt_h3", state: "succeeded", at: "2026-11-28T17:20:00Z" },
        { kind: "query", id: "stmt_h4", state: "succeeded", at: "2026-11-28T14:05:00Z" },
        { kind: "query", id: "stmt_gone", state: "succeeded", at: "2026-11-27T10:00:00Z" },
      ],
    },
  },
  [at("queries")]: { json: (params: URLSearchParams) => queryList(params, QUERIES) },
  [at("runs")]: {
    json: (params: URLSearchParams) => ({
      items: RUNS.filter(
        (r) => r.state === (params.get("state") ?? r.state) && r.job_id === (params.get("job") ?? r.job_id),
      ),
    }),
  },
  [at("alerts")]: { json: { items: ALERTS } },
  [at("me/capabilities")]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "alerts", "dashboards"] } },
};

const QUIET: Overrides = {
  [at("home")]: { json: { ...HOME, recent: [], failed_runs: [] } },
  [at("queries")]: { json: { items: [] } },
  [at("jobs")]: { json: { items: [] } },
  [at("jobs/fires")]: { json: { items: [] } },
};

/** Schemas, and no table in them. */
export const NO_TABLES: Overrides = {
  [at("catalogs")]: { json: { items: [CATALOGS.items[0]] } },
  [at("schemas/sch_sales/objects")]: { json: { items: [] } },
  [at("schemas/sch_ops/objects")]: { json: { items: [] } },
};
export const FIRST_DAY: Overrides = { ...QUIET, ...NO_TABLES };

/** No grant on any data, and no right to bring some. */
export const INVITED: Overrides = {
  ...QUIET,
  [at("catalogs")]: { json: { items: [] } },
  [at("me/capabilities")]: {
    json: {
      ...CAPABILITIES,
      verbs: { ...CAPABILITIES.verbs, catalog: [], connection: [] },
      pages: CAPABILITIES.pages.filter((p) => p !== "access" && p !== "settings"),
    },
  },
};
