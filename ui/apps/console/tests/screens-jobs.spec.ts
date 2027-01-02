// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the jobs and run pages: see `page-pictures.ts`.
import { CAPABILITIES_CREATE_JOB, COMPARE_PAGE, COMPUTES, NOW } from "./stubs";
import { PIPELINES, PLAN, RUNNING } from "./stubs-pipelines";
import { pagePictures } from "./page-pictures";

const CAN_CREATE = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
};

pagePictures([
  { name: "jobs", path: "/w/acme/jobs", ready: "Jobs", at: NOW, overrides: CAN_CREATE },
  { name: "pipelines", path: "/w/acme/pipelines", ready: "Pipelines", at: NOW },
  { name: "pipeline", path: "/w/acme/pipelines/pl_orders", ready: "orders_daily", at: NOW },
  { name: "pipeline-copy", path: "/w/acme/pipelines/pl_copy", ready: "orders_daily, Asha Rao", at: NOW },
  {
    name: "pipeline-copy-table",
    path: "/w/acme/pipelines/pl_copy?table=main.sales.orders_raw",
    ready: "main.sales.orders_raw",
    at: NOW,
  },
  { name: "pipeline-run", path: "/w/acme/pipelines/pl_orders/runs/run_3", ready: /^Run of/, at: NOW },
  {
    name: "pipeline-run-continuous",
    path: "/w/acme/pipelines/pl_orders/runs/run_4",
    ready: /^Run of/,
    at: NOW,
    overrides: {
      [`GET ${PIPELINES}/pl_orders/updates/run_4`]: {
        json: {
          ...RUNNING,
          continuous: true,
          restarts_last_hour: 2,
          compute_id: "cmp-2",
          state: "waiting",
          wait_reason: "compute_unreachable",
        },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/cmp-2": {
        json: COMPUTES.items.find((c) => c.id === "cmp-2"),
      },
    },
  },
  {
    name: "pipeline-schedule",
    path: "/w/acme/pipelines/pl_orders?tab=schedule",
    ready: "When it updates",
    at: NOW,
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
  {
    name: "pipeline-dataset",
    path: "/w/acme/pipelines/pl_orders?dataset=main.sales.orders_by_day",
    ready: "orders_daily",
    at: NOW,
  },
  { name: "pipeline-run-graph", path: "/w/acme/pipelines/pl_orders/runs/run_3?tab=graph", ready: /^Run of/, at: NOW },
  { name: "pipeline-run-events", path: "/w/acme/pipelines/pl_orders/runs/run_3?tab=events", ready: /^Run of/, at: NOW },
  { name: "pipeline-versions", path: "/w/acme/pipelines/pl_orders?tab=versions", ready: "Versions", at: NOW },
  { name: "pipeline-version", path: "/w/acme/pipelines/pl_orders?version=3", ready: "Versions", at: NOW },
  {
    name: "pipeline-settings",
    path: "/w/acme/pipelines/pl_orders?tab=settings",
    ready: "Name, storage and delete",
    at: NOW,
  },
  {
    name: "pipeline-edit",
    path: "/w/acme/pipelines/pl_orders/edit",
    ready: "orders_daily",
    at: NOW,
    part: ".cm-content",
  },
  {
    name: "pipeline-change",
    path: "/w/acme/pipelines/pl_orders/edit?change=1",
    ready: "orders_daily",
    at: NOW,
    overrides: { [`POST ${PIPELINES}/pl_orders:validate`]: { json: PLAN } },
    then: (page) => page.getByRole("button", { name: "See your change" }).click(),
    part: ".k-page:not(.pe) > .said",
  },
  { name: "job", path: "/w/acme/jobs/daily_device_stats", ready: "daily_device_stats", at: NOW },
  { name: "run", path: "/w/acme/jobs/daily_device_stats/runs/run_212", ready: "Yesterday, 02:00", at: NOW },
  {
    name: "job-compare",
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    at: NOW,
    part: ".jc-pick",
    overrides: COMPARE_PAGE,
  },
  {
    name: "jobs-new",
    path: "/w/acme/jobs?new=job",
    ready: "Jobs",
    at: NOW,
    part: "dialog .k-list",
    overrides: CAN_CREATE,
  },
  {
    name: "jobs-new-query",
    path: "/w/acme/jobs?new=query",
    ready: "Jobs",
    at: NOW,
    part: "dialog .jb-window",
    overrides: CAN_CREATE,
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
  {
    name: "job-new",
    path: "/w/acme/jobs/new",
    ready: "New job",
    at: NOW,
    part: ".jb-fields",
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
  {
    name: "job-edit-step",
    path: "/w/acme/jobs/daily_device_stats/edit?step=extract",
    ready: /^(daily_device_stats|extract)$/,
    at: NOW,
    part: ".jb-fields",
  },
  { name: "jobs-schedule", path: "/w/acme/jobs/schedule", ready: "Schedule", at: NOW },
  {
    name: "job-edit",
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "daily_device_stats",
    at: NOW,
    part: ".jb-fields",
    // The schedule's next run is asked for a moment after the form shows.
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
]);
