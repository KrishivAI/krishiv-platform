// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the jobs and run pages: see `page-pictures.ts`.
import { COMPARE_PAGE, NOW } from "./stubs";
import { ACCESS } from "./stubs-pipelines";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "jobs", path: "/w/acme/jobs", ready: "Jobs", at: NOW },
  { name: "pipelines", path: "/w/acme/pipelines", ready: "Pipelines", at: NOW },
  { name: "pipeline", path: "/w/acme/pipelines/pl_orders", ready: "orders_daily", at: NOW },
  { name: "pipeline-run", path: "/w/acme/pipelines/pl_orders/runs/run_3", ready: /^Run of/, at: NOW },
  { name: "pipeline-runs", path: "/w/acme/pipelines/pl_orders?tab=runs", ready: "orders_daily", at: NOW },
  {
    name: "pipeline-schedule",
    path: "/w/acme/pipelines/pl_orders?tab=schedule",
    ready: "orders_daily",
    at: NOW,
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
  {
    name: "pipeline-permissions",
    path: "/w/acme/pipelines/pl_orders?tab=permissions",
    ready: "orders_daily",
    at: NOW,
    // The tab shows only to who may change the access.
    overrides: {
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: ACCESS },
    },
  },
  {
    name: "pipeline-dataset",
    path: "/w/acme/pipelines/pl_orders?dataset=main.sales.orders_by_day",
    ready: "orders_daily",
    at: NOW,
  },
  { name: "pipeline-run-graph", path: "/w/acme/pipelines/pl_orders/runs/run_3?tab=graph", ready: /^Run of/, at: NOW },
  { name: "pipeline-run-events", path: "/w/acme/pipelines/pl_orders/runs/run_3?tab=events", ready: /^Run of/, at: NOW },
  { name: "pipeline-versions", path: "/w/acme/pipelines/pl_orders?tab=versions", ready: "orders_daily", at: NOW },
  { name: "pipeline-version", path: "/w/acme/pipelines/pl_orders?version=3", ready: "orders_daily", at: NOW },
  { name: "pipeline-settings", path: "/w/acme/pipelines/pl_orders?tab=settings", ready: "orders_daily", at: NOW },
  {
    name: "pipeline-edit",
    path: "/w/acme/pipelines/pl_orders/edit",
    ready: "orders_daily",
    at: NOW,
    part: ".cm-content",
  },
  { name: "job", path: "/w/acme/jobs/daily_device_stats", ready: "daily_device_stats", at: NOW },
  { name: "run", path: "/w/acme/jobs/daily_device_stats/runs/run_212", ready: "Run run_212", at: NOW },
  {
    name: "job-compare",
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    at: NOW,
    part: ".jc-pick",
    overrides: COMPARE_PAGE,
  },
  { name: "job-new", path: "/w/acme/jobs/new", ready: "New job", at: NOW },
  { name: "jobs-schedule", path: "/w/acme/jobs/schedule", ready: "Schedule", at: NOW },
  {
    name: "job-edit",
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "Edit daily_device_stats",
    at: NOW,
    // The schedule's next five runs are asked for a moment after the form shows.
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
]);
