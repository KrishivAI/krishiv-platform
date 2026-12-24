// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What projects deployed, as the server's `GET …/projects` routes answer it to an admin: a shared target with three
// deployments, the newest partly applied, and a per-person one.
const ROOT = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/projects";

export const ASHA = { id: "usr_asha", name: "Asha Rao", active: true };
export const PRIYA = { id: "usr_priya", name: "Priya Shah", active: true };
export const RAVI = { id: "usr_ravi", name: "Ravi Iyer", active: false };
const VERSIONS = ["a1", "b2", "c3", "d4"].map((pair) => `sha256:${pair.repeat(32)}`);

/** A deployment as a target's list holds it; number 2 follows number 1. */
export const deployment = (n: number, extra: Record<string, unknown> = {}) => ({
  id: `pdep_${n}`,
  version: VERSIONS[n - 1],
  previous: n > 1 ? VERSIONS[n - 2] : null,
  state: "done",
  outcome: "done",
  stored: true,
  by: "Asha Rao",
  by_id: "usr_asha",
  run_as: ASHA,
  rollback_to: null,
  created_at: `2026-11-2${n + 4}T09:00:00Z`,
  ended_at: `2026-11-2${n + 4}T09:00:42Z`,
  cancel_asked: false,
  ...extra,
});

export const PARTIAL = deployment(3, { state: "partial", outcome: "partial" });
const FIRST = deployment(1, { state: "superseded", stored: false });
const SECOND = deployment(2, { state: "superseded" });

/** The newest deployment with its resources: one made, one failed, one not reached. */
export const DETAIL = {
  ...PARTIAL,
  resources: [
    {
      address: "table/orders",
      action: "create",
      object_id: "tbl_orders",
      state: "done",
      error: null,
      error_class: null,
    },
    {
      address: "job/daily_device_stats",
      action: "update",
      object_id: "job_daily_device_stats",
      state: "failed",
      error: "The compute nightly does not exist.",
      error_class: "KRISHIV_COMPUTE_NOT_FOUND",
    },
    {
      address: "job/orders_rollup",
      action: "create",
      object_id: null,
      state: "not_run",
      error: null,
      error_class: null,
    },
  ],
};

export const PROD = {
  project: "sales",
  target: "prod",
  per_person: false,
  owner: ASHA,
  current: PARTIAL,
  people: null,
  people_truncated: false,
};

/** What was changed outside the project since: a job edited, a secret's value, a table's columns, and a schema gone. */
export const DRIFT = {
  deployment: PARTIAL,
  checked_at: "2026-11-28T17:41:00Z",
  items: [
    {
      address: "job/daily_device_stats",
      object_id: "job_daily_device_stats",
      change: "edited",
      fields: [
        { name: "schedule", hidden: false, deployed: "0 6 * * *", now: "0 7 * * *" },
        { name: "timeout_seconds", hidden: false, deployed: null, now: 3600 },
      ],
    },
    { address: "schema/staging", object_id: null, change: "deleted", fields: [] },
    {
      address: "secret/warehouse_password",
      object_id: "sec_warehouse",
      change: "edited",
      fields: [{ name: "value", hidden: true, deployed: null, now: null }],
    },
    {
      address: "table/orders",
      object_id: "tbl_orders",
      change: "edited",
      fields: [
        {
          name: "columns",
          hidden: false,
          deployed: [
            { name: "id", type: "bigint" },
            { name: "total", type: "decimal(10,2)" },
          ],
          now: [
            { name: "id", type: "bigint" },
            { name: "total", type: "decimal(18,2)" },
          ],
        },
      ],
    },
  ],
};

/** The per-person target as an admin reads it who has deployed nothing there. */
export const DEV = {
  project: "sales",
  target: "dev",
  per_person: true,
  owner: null as typeof ASHA | null,
  current: null as ReturnType<typeof deployment> | null,
  people: [
    { person: PRIYA, current_deployment: "pdep_4" },
    { person: RAVI, current_deployment: null },
  ],
  people_truncated: false,
};

export const PROJECTS = {
  items: [
    {
      project: "sales",
      target: "dev",
      per_person: true,
      owner: null,
      current_deployment: null,
      people: 2,
      inactive_people: 1,
    },
    {
      project: "sales",
      target: "prod",
      per_person: false,
      owner: ASHA,
      current_deployment: "pdep_3",
      people: null,
      inactive_people: null,
    },
  ],
  next_page_token: null,
};

const PRIYAS = deployment(4, { previous: null, by: "Priya Shah", by_id: "usr_priya", run_as: PRIYA });

/** The answer to a read under `GET …/projects`, if the path is one. */
export function projectAnswer(path: string, params: URLSearchParams): unknown {
  switch (path.startsWith(ROOT) ? path.slice(ROOT.length) : undefined) {
    case "":
      return PROJECTS;
    case "/sales/targets/prod":
      return PROD;
    case "/sales/targets/prod/drift":
      return DRIFT;
    case "/sales/targets/prod/deployments":
      return { items: [PARTIAL, SECOND, FIRST], next_page_token: null };
    case "/sales/targets/prod/deployments/pdep_3":
      return DETAIL;
    case "/sales/targets/prod/deployments/pdep_3/bundle":
      return { tar: true };
    case "/sales/targets/dev":
      return params.get("person") === PRIYA.id ? { ...DEV, owner: PRIYA, current: PRIYAS } : DEV;
    case "/sales/targets/dev/deployments":
      return { items: params.get("person") === PRIYA.id ? [PRIYAS] : [], next_page_token: null };
  }
  return undefined;
}
