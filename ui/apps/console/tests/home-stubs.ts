// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A busy Home: an alert that fires, a failed run, recent work of each kind and queries that run.
import { ALERTS } from "./alerts-stubs";
import { CAPABILITIES, fullRun, HOME, JOB_RUNS, type Overrides, queryList, queryRow, WORKSPACE } from "./stubs";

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
  fullRun(300, "running", { job_name: "orders_rollup", started_at: "2026-11-28T17:33:00Z", ended_at: null }),
  ...JOB_RUNS.items,
];

export const BUSY_HOME: Overrides = {
  [at("home")]: {
    json: {
      ...HOME,
      recent: [
        { kind: "query", id: "stmt_h1", state: "running", at: "2026-11-28T17:38:40Z" },
        { kind: "query", id: "stmt_h3", state: "succeeded", at: "2026-11-28T17:20:00Z" },
        { kind: "query", id: "stmt_h4", state: "succeeded", at: "2026-11-28T14:05:00Z" },
        { kind: "query", id: "stmt_gone", state: "succeeded", at: "2026-11-27T10:00:00Z" },
      ],
      failed_runs: [{ kind: "run", id: "run_212", state: "failed", at: "2026-11-28T16:00:00Z" }],
    },
  },
  [at("queries")]: { json: (params: URLSearchParams) => queryList(params, QUERIES) },
  [at("runs")]: {
    json: (params: URLSearchParams) => ({ items: RUNS.filter((r) => r.state === params.get("state")) }),
  },
  [at("alerts")]: { json: { items: ALERTS } },
  [at("me/capabilities")]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "alerts"] } },
};
