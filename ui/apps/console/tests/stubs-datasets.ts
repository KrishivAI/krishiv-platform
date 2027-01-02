// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A materialized view that the pipeline `orders_daily` fills: its page, its state, its updates and its use. To the
// catalog it is a table, as a deploy makes it.
import type { components } from "../src/lib/api/schema.gen";
import { lookedUp, OBJECT_ORDER, type Overrides } from "./stubs";

type Schemas = components["schemas"];
const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const DATASET = `${WS}/datasets/main.sales.orders_by_day`;

export const STATE_API = `GET ${DATASET}/state`;
export const UPDATES_API = `GET ${DATASET}/refreshes`;
export const USAGE_API = `GET ${DATASET}/usage`;
export const RUN_API = `POST ${WS}/pipelines/pl_orders:run`;
export const DATASET_PATH = "/w/acme/catalog/main/sales/orders_by_day?tab=updates";

export const STATE: Schemas["DatasetState"] = {
  dataset_id: "pds_orders_by_day",
  blocks: [],
  full_name: "main.sales.orders_by_day",
  kind: "materialized_view",
  state: "fresh",
  refreshing: false,
  filled: true,
  last_refresh_at: "2026-11-28T16:41:12Z",
  last_method: "incremental",
  seen_at: "2026-11-28T17:10:00Z",
  // The pipeline spells it in its own way.
  pipeline: { id: "pl_orders", name: "orders_daily", dataset: "main.Sales.orders_by_day", may_run: true },
};

export const UPDATES: Schemas["DatasetRefreshEntry"][] = [
  {
    id: "plu_4",
    state: "completed",
    queued_at: "2026-11-28T16:40:58Z",
    started_at: "2026-11-28T16:41:00Z",
    committed_at: "2026-11-28T16:41:12Z",
    ended_at: "2026-11-28T16:41:12Z",
    method: "incremental",
    reasons: [],
  },
  {
    id: "plu_3",
    state: "failed",
    queued_at: "2026-11-27T05:00:00Z",
    started_at: "2026-11-27T05:00:02Z",
    ended_at: "2026-11-27T05:00:06Z",
    reasons: [],
    error_class: "DIVIDE_BY_ZERO",
  },
  {
    id: "plu_2",
    state: "completed",
    queued_at: "2026-11-26T05:00:00Z",
    started_at: "2026-11-26T05:00:02Z",
    committed_at: "2026-11-26T05:00:50Z",
    ended_at: "2026-11-26T05:00:50Z",
    method: "full",
    reason: "CHANGE_FEED_UNAVAILABLE",
    reasons: ["CHANGE_FEED_UNAVAILABLE", "NON_DETERMINISTIC"],
    reason_text: "The source keeps no change feed.",
  },
  {
    id: "plu_1",
    state: "completed",
    queued_at: "2026-11-25T05:00:00Z",
    started_at: "2026-11-25T05:00:02Z",
    committed_at: "2026-11-25T05:00:32Z",
    ended_at: "2026-11-25T05:00:32Z",
    method: "initial",
    reasons: [],
  },
];

const USAGE: Schemas["DatasetUsage"] = {
  days: 30,
  usage: [{ day: "2026-11-26" }, { day: "2026-11-27", reads: 1200 }, { day: "2026-11-28", reads: 34 }],
};

export const DATASET_PAGE: Overrides = {
  ...lookedUp("tbl_orders_by_day", "table", "main.sales.orders_by_day"),
  [`GET ${WS}/objects/tbl_orders_by_day`]: {
    json: {
      ...OBJECT_ORDER,
      id: "tbl_orders_by_day",
      kind: "table",
      name: "orders_by_day",
      full_name: "main.sales.orders_by_day",
      comment: "Orders by day.",
    },
  },
  [STATE_API]: { json: STATE },
  [UPDATES_API]: { json: { items: UPDATES } },
  [USAGE_API]: { json: USAGE },
};

/** The list of materialized views and streaming tables. */
export const VIEWS_API = `GET ${WS}/datasets`;
export const VIEWS: Schemas["DatasetSummary"][] = [
  {
    table: "mv_1",
    full_name: "main.sales.orders_by_day",
    kind: "materialized_view",
    state: "fresh",
    refreshing: true,
    last_refresh_at: "2026-11-28T16:41:12Z",
    last_method: "incremental",
    pipeline: { id: "pl_orders", name: "orders_daily", dataset: "main.Sales.orders_by_day", may_run: true },
    usage: { refresh_compute_ms: 92_000, reads: 1234, days_known: 30, last_read_at: "2026-11-28T16:00:00Z" },
  },
  {
    table: "st_1",
    full_name: "main.sales.a_rather_long_name_of_a_streaming_table_of_device_events",
    kind: "streaming_table",
    state: "blocked_by_policy",
    refreshing: false,
  },
];
export const VIEWS_PAGE: Overrides = { [VIEWS_API]: { json: { items: VIEWS } } };
