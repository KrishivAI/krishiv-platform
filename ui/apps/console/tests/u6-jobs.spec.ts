// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the jobs and run pages: see `page-gates.ts`.
import { CAPABILITIES_CREATE_JOB, COMPARE_PAGE } from "./stubs";
import { pageGates } from "./page-gates";

const CAN_CREATE = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_JOB },
};

pageGates([
  { path: "/w/acme/jobs", ready: "Jobs", controls: 17, overrides: CAN_CREATE },
  { path: "/w/acme/pipelines", ready: "Pipelines", controls: 19 },
  { path: "/w/acme/pipelines/pl_orders", ready: "orders_daily", longReady: "orders_daily", controls: 25 },
  { path: "/w/acme/pipelines/pl_orders/runs/run_3", ready: /^Run of/, longReady: /./, controls: 18 },
  {
    path: "/w/acme/pipelines/pl_orders?tab=settings",
    ready: "orders_daily",
    longReady: "orders_daily",
    controls: 24,
  },
  {
    path: "/w/acme/pipelines/pl_orders/edit",
    ready: "orders_daily",
    longReady: "orders_daily",
    controls: 19,
    part: ".cm-content",
  },
  {
    path: "/w/acme/jobs/daily_device_stats",
    ready: "daily_device_stats",
    longReady: "daily_device_stats",
    controls: 29,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/runs/run_212",
    ready: "Yesterday, 02:00",
    longReady: /02:00/,
    controls: 24,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    longReady: /./,
    controls: 21,
    overrides: COMPARE_PAGE,
  },
  { path: "/w/acme/jobs/new", ready: "New job", controls: 30, part: ".jb-fields" },
  { path: "/w/acme/jobs/schedule", ready: "Schedule", controls: 15 },
  {
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "daily_device_stats",
    longReady: "daily_device_stats",
    controls: 33,
    part: ".jb-fields",
  },
]);
