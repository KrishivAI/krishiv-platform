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
  current_version: 3,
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

export const VERSIONS = [version(3, "saved"), version(2, "live"), version(1, "superseded")];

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
  compared_with: 2,
  datasets: [
    dataset("main.sales.orders_raw", "unchanged", { reads: ["main.sales.orders"] }),
    dataset("main.sales.orders_new", "added"),
    dataset("main.sales.orders_by_day", "definition_changed", {
      reasons: ["The query changed."],
      reads: ["main.sales.orders_raw"],
      decisions: ["keep", "full_refresh"],
      full_refresh_may_lose_data: true,
    }),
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
    case "/pl_orders/versions":
    case "/pl_old/versions":
      return { items: VERSIONS };
    case "/pl_devices/versions":
      return { items: [version(1, "live", { source: "rath:devices@4" })] };
    case "/pl_orders/versions/3":
      return { ...VERSIONS[0], files: FILES };
    case "/pl_orders/versions/2":
      return { ...VERSIONS[1], files: OLD_FILES };
    case "/pl_orders/versions/1":
      return { ...VERSIONS[2], files: OLD_FILES };
    case "/pl_devices/versions/1":
      return { ...version(1, "live"), files: FILES };
  }
  return undefined;
}
