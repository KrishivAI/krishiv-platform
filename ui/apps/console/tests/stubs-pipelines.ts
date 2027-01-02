// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Pipelines, as the server's `GET …/pipelines` routes answer them: one made in the console and deployed, one a project
// manages, and a deleted one.
import type { components } from "../src/lib/api/schema.gen";

type Schemas = components["schemas"];

export const PIPELINES = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/pipelines";

/** The person signed in (`ME` in stubs.ts), so the pages call them "You". */
const ASHA: Schemas["PipelinePrincipal"] = { kind: "person", id: "m-1", name: "Asha Rao" };
const PRIYA: Schemas["PipelinePrincipal"] = { kind: "person", id: "usr_priya", name: "Priya Shah" };

export const ORDERS: Schemas["Pipeline"] = {
  id: "pl_orders",
  name: "orders_daily",
  description: "Orders by day, for the finance report.",
  storage: "main.sales._pipelines/orders_daily",
  managed_by: "console",
  mode: "triggered",
  current_version: 3,
  state: "active",
  owner: ASHA,
  run_as: ASHA,
  created_at: "2026-11-20T09:00:00Z",
  updated_at: "2026-11-28T16:41:00Z",
  version: 7,
};

export const MANAGED: Schemas["Pipeline"] = {
  ...ORDERS,
  id: "pl_devices",
  name: "device_events",
  description: "",
  managed_by: "project:prj_devices",
  mode: "triggered",
  current_version: 1,
  owner: PRIYA,
  run_as: PRIYA,
  version: 1,
};

export const GONE: Schemas["Pipeline"] = {
  ...ORDERS,
  id: "pl_old",
  name: "orders_old",
  deleted_at: "2026-11-27T10:00:00Z",
};

/** The signed-in person's copy of `orders_daily`, to test a change. */
export const COPY: Schemas["Pipeline"] = {
  ...ORDERS,
  id: "pl_copy",
  name: "orders_daily_asha_rao_1f3c",
  description: "",
  storage: "main.sales_asha_rao_1f3c._pipelines/orders_daily",
  current_version: 1,
  created_at: "2026-11-26T09:00:00Z",
  updated_at: "2026-11-28T09:04:00Z",
  copy: {
    of: "pl_orders",
    kind: "per_user",
    last_update_at: "2026-11-28T09:04:00Z",
    expires_at: "2026-12-12T09:04:00Z",
  },
};

export const PRIYAS_COPY: Schemas["Pipeline"] = {
  ...COPY,
  id: "pl_copy_2",
  name: "orders_daily_priya_shah_77ab",
  owner: PRIYA,
  run_as: PRIYA,
  copy: {
    of: "pl_orders",
    kind: "per_user",
    last_update_at: "2026-11-20T09:04:00Z",
    expires_at: "2026-12-04T09:04:00Z",
  },
};

export const DIFF: Schemas["PipelineDiff"] = {
  of: "pl_orders",
  production_moved: false,
  note: "Tables that the caller may not read are left out.",
  datasets: [
    {
      name: "main.sales.orders_raw",
      copy: "main.sales_asha_rao_1f3c.orders_raw",
      change: "definition_changed" as Schemas["DatasetClass"],
      columns: [
        {
          name: "amount",
          change: "type_changed" as Schemas["ColumnChange"],
          copy_type: "double",
          production_type: "decimal(10, 2)",
        },
        { name: "channel", change: "added" as Schemas["ColumnChange"], copy_type: "string" },
        { name: "note", change: "removed" as Schemas["ColumnChange"], production_type: "string" },
      ],
      rows: { copy: 9120, production: 9125 },
    },
    {
      name: "main.sales.orders_by_day",
      copy: "main.sales_asha_rao_1f3c.orders_by_day",
      change: "unchanged" as Schemas["DatasetClass"],
      columns: [],
      rows: { copy: 365, production: 365 },
    },
  ],
};

export const PROJECT_TEXT =
  "name: orders_daily\nstorage: main.sales._pipelines/orders_daily\nlibraries:\n  - glob:\n      include: sql/**\n";
export const ORDERS_SQL =
  "CREATE MATERIALIZED VIEW orders_by_day AS\nSELECT day, sum(amount) AS amount\nFROM main.sales.orders\nGROUP BY day;\n";

export const FILES: Schemas["PipelineFile"][] = [
  { path: "spark-pipeline.yml", content: PROJECT_TEXT },
  { path: "sql/orders.sql", content: ORDERS_SQL },
];

/** A version as the list holds it: without its files. */
export const version = (
  number: number,
  state: string,
  extra: Partial<Schemas["PipelineVersion"]> = {},
): Schemas["PipelineVersion"] => ({
  id: `${number}`,
  number,
  state: state as Schemas["PipelineVersion"]["state"],
  source: "console",
  created_by: ASHA,
  created_at: `2026-11-2${number + 4}T09:00:00Z`,
  ...extra,
});

/** The engine counts its own versions: 40 and 41 are numbers 1 and 2 here. */
export const VERSIONS = [
  version(3, "saved"),
  version(2, "live", { engine_version: 41 }),
  version(1, "superseded", { engine_version: 40 }),
];

const OLD_FILES: Schemas["PipelineFile"][] = [
  { path: "spark-pipeline.yml", content: PROJECT_TEXT },
  { path: "sql/orders.sql", content: ORDERS_SQL.replace("sum(amount)", "count(*)") },
];

const dataset = (
  name: string,
  change: string,
  extra: Partial<Schemas["PlannedDataset"]> = {},
): Schemas["PlannedDataset"] => ({
  name,
  kind: "materialized_view" as Schemas["PlannedDataset"]["kind"],
  change: change as Schemas["PlannedDataset"]["change"],
  reasons: [],
  warnings: [],
  reads: [],
  user_code: false,
  decisions: [],
  full_refresh_may_lose_data: false,
  ...extra,
});

/** Version 3 against version 2: one dataset needs a choice, one is new, one stays. */
export const PLAN: Schemas["PipelinePlan"] = {
  version: 3,
  fingerprint: "fp-1",
  // A version of the engine, which counts its own.
  compared_with: 41,
  datasets: [
    dataset("main.sales.orders_raw", "unchanged", { reads: ["main.sales.orders"] }),
    dataset("main.sales.orders_new", "added"),
    dataset("main.sales.orders_by_day", "definition_changed", {
      reasons: ["The query changed"],
      reads: ["main.sales.orders_raw"],
      decisions: ["keep", "full_refresh"],
      full_refresh_may_lose_data: true,
    }),
  ],
};

const run = (id: string, extra: Partial<Schemas["PipelineRun"]> = {}): Schemas["PipelineRun"] => ({
  id,
  state: "completed",
  trigger: "manual",
  requested_by: PRIYA,
  run_as: "Asha Rao",
  all_datasets: true,
  datasets: [],
  full_refresh: [],
  include_downstream: false,
  cancel_requested: false,
  continuous: false,
  error_message_withheld: false,
  version: 2,
  queued_at: "2026-11-28T06:12:00Z",
  started_at: "2026-11-28T06:12:03Z",
  ended_at: "2026-11-28T06:14:08Z",
  ...extra,
});

/** Under way since 20 seconds before `NOW`. */
export const RUNNING = run("run_4", {
  state: "running",
  requested_by: ASHA,
  queued_at: "2026-11-28T17:40:38Z",
  started_at: "2026-11-28T17:40:40Z",
  ended_at: undefined,
  refreshes: [
    { name: "main.sales.orders_raw", state: "completed", method: "append" },
    { name: "main.sales.orders_new", state: "running" },
    { name: "main.sales.orders_by_day", state: "queued" },
  ],
});

export const FAILED = run("run_3", {
  state: "failed",
  error_class: "DIVIDE_BY_ZERO",
  error_message: "Division by zero in main.sales.orders_new.",
  refreshes: [
    { name: "main.sales.orders_raw", state: "completed", method: "append" },
    { name: "main.sales.orders_new", state: "failed", error_class: "DIVIDE_BY_ZERO" },
    { name: "main.sales.orders_by_day", state: "skipped", reason: "A dataset it reads failed." },
  ],
});

/** One chosen dataset, by the person signed in. */
export const CHOSEN = run("run_2", {
  requested_by: ASHA,
  all_datasets: false,
  datasets: ["main.sales.orders_by_day"],
  include_downstream: true,
  queued_at: "2026-11-27T09:00:00Z",
  started_at: "2026-11-27T09:00:01Z",
  ended_at: "2026-11-27T09:00:43Z",
  refreshes: [{ name: "main.sales.orders_by_day", state: "completed", method: "incremental" }],
});

/** What the deployed version's datasets read. */
export const GRAPH: Schemas["PipelineGraph"] = {
  version: 2,
  hidden: false,
  datasets: [
    { name: "main.sales.orders_raw", kind: "streaming_table", reads: [{ name: "main.sales.orders", dataset: false }] },
    {
      name: "main.sales.orders_new",
      kind: "temporary_view",
      reads: [{ name: "main.sales.orders_raw", dataset: true }],
    },
    {
      name: "main.sales.orders_by_day",
      kind: "materialized_view",
      reads: [{ name: "main.sales.orders_raw", dataset: true }],
    },
  ],
};

const COPY_GRAPH: Schemas["PipelineGraph"] = {
  version: 1,
  hidden: false,
  datasets: [
    {
      name: "main.sales_asha_rao_1f3c.orders_raw",
      kind: "streaming_table",
      reads: [{ name: "main.sales.orders", dataset: false }],
    },
    {
      name: "main.sales_asha_rao_1f3c.orders_by_day",
      kind: "materialized_view",
      reads: [{ name: "main.sales_asha_rao_1f3c.orders_raw", dataset: true }],
    },
  ],
};

/** The update that built the copy. */
export const BUILT = run("run_9", {
  requested_by: ASHA,
  version: 1,
  queued_at: "2026-11-28T09:02:00Z",
  started_at: "2026-11-28T09:02:02Z",
  ended_at: "2026-11-28T09:04:00Z",
});

const event = (
  runId: string,
  seq: number,
  at: string,
  kind: string,
  detail: Schemas["PipelineEvent"]["detail"] = {},
  dataset?: string,
): Schemas["PipelineEvent"] => ({
  id: `${runId}:${seq}`,
  run: runId,
  seq,
  at,
  kind,
  source: kind === "queued" ? "platform" : "engine",
  detail,
  ...(dataset ? { dataset } : {}),
});

/** The events of all runs, newest first. */
export const EVENTS: Schemas["PipelineEvent"][] = [
  event("run_4", 3, "2026-11-28T17:40:52Z", "dataset_state", { state: "completed" }, "main.sales.orders_raw"),
  event("run_4", 2, "2026-11-28T17:40:41Z", "started"),
  event("run_4", 1, "2026-11-28T17:40:38Z", "queued"),
  event("run_3", 6, "2026-11-28T06:14:08Z", "ended", { state: "failed", error_class: "DIVIDE_BY_ZERO" }),
  event(
    "run_3",
    5,
    "2026-11-28T06:14:02Z",
    "dataset_state",
    { state: "failed", error_class: "DIVIDE_BY_ZERO" },
    "main.sales.orders_new",
  ),
  event("run_3", 4, "2026-11-28T06:13:10Z", "dataset_state", { state: "completed" }, "main.sales.orders_raw"),
  event("run_3", 3, "2026-11-28T06:12:09Z", "full_refresh", { reason: "The query changed" }, "main.sales.orders_raw"),
  event("run_3", 2, "2026-11-28T06:12:04Z", "started"),
  event("run_3", 1, "2026-11-28T06:12:00Z", "queued"),
];

export const TRIGGERS: Schemas["PipelineTriggers"] = {
  triggers: [
    {
      trigger: { kind: "cron", expression: "0 6 * * *", time_zone: "Europe/Berlin" },
      next_run_at: "2026-11-29T05:00:00Z",
    },
    { trigger: { kind: "target_lag", seconds: 7200 }, attainable: false },
  ],
};

export function pipelineAnswer(path: string, params: URLSearchParams): unknown {
  if (!path.startsWith(PIPELINES)) return undefined;
  switch (path.slice(PIPELINES.length)) {
    case "": {
      if (params.get("deleted") === "true") return { items: [GONE] };
      const q = params.get("q") ?? "";
      const mine = params.get("owner") === "me";
      return { items: [ORDERS, MANAGED].filter((p) => p.name.includes(q) && (!mine || p.owner.id === ASHA.id)) };
    }
    case "/pl_orders":
      return ORDERS;
    case "/pl_devices":
      return MANAGED;
    case "/pl_old":
      return GONE;
    case "/pl_copy":
      return COPY;
    case "/pl_orders/copies":
      return { items: [COPY, PRIYAS_COPY] };
    case "/pl_devices/copies":
      return { items: [] };
    case "/pl_copy/diff":
      return DIFF;
    case "/pl_copy/versions":
      return { items: [version(1, "live")] };
    case "/pl_copy/updates":
      return { items: [BUILT] };
    case "/pl_copy/updates/run_9":
      return BUILT;
    case "/pl_copy/graph":
      return COPY_GRAPH;
    case "/pl_copy/triggers":
      return { triggers: [] };
    case "/pl_orders/versions":
    case "/pl_old/versions":
      return { items: VERSIONS };
    case "/pl_devices/versions":
      return { items: [version(1, "live", { source: "rath:devices@4" })] };
    case "/pl_orders/updates":
      return { items: [FAILED, CHOSEN] };
    case "/pl_devices/updates":
    case "/pl_old/updates":
      return { items: [] };
    case "/pl_orders/updates/run_4":
      return RUNNING;
    case "/pl_orders/updates/run_3":
      return FAILED;
    case "/pl_orders/updates/run_2":
      return CHOSEN;
    case "/pl_orders/versions/3":
      return { ...VERSIONS[0], files: FILES };
    case "/pl_orders/versions/2":
      return { ...VERSIONS[1], files: OLD_FILES };
    case "/pl_orders/versions/1":
      return { ...VERSIONS[2], files: OLD_FILES };
    case "/pl_devices/versions/1":
      return { ...version(1, "live"), files: FILES };
    case "/pl_orders/graph":
    case "/pl_devices/graph":
    case "/pl_old/graph":
      return GRAPH;
    case "/pl_orders/events":
      return { items: EVENTS };
    case "/pl_devices/events":
    case "/pl_old/events":
      return { items: [] };
    case "/pl_orders/triggers":
    case "/pl_devices/triggers":
      return TRIGGERS;
    case "/pl_old/triggers":
      return { triggers: [] };
  }
  return undefined;
}
