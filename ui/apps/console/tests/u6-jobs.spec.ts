// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the jobs and run pages: see `page-gates.ts`.
import { COMPARE_PAGE } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/jobs", ready: "Jobs", controls: 24 },
  { path: "/w/acme/pipelines", ready: "Pipelines", controls: 23 },
  { path: "/w/acme/pipelines/pl_orders", ready: "orders_daily", longReady: "orders_daily", controls: 23 },
  { path: "/w/acme/pipelines/pl_orders/runs/run_3", ready: /^Run of/, longReady: /./, controls: 23 },
  {
    path: "/w/acme/pipelines/pl_orders?tab=settings",
    ready: "orders_daily",
    longReady: "orders_daily",
    controls: 25,
  },
  {
    path: "/w/acme/pipelines/pl_orders/edit",
    ready: "orders_daily",
    longReady: "orders_daily",
    controls: 23,
    part: ".cm-content",
  },
  {
    path: "/w/acme/jobs/daily_device_stats",
    ready: "daily_device_stats",
    longReady: "daily_device_stats",
    controls: 26,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/runs/run_212",
    ready: "Run run_212",
    longReady: /run_212/,
    controls: 30,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    longReady: /./,
    controls: 25,
    overrides: COMPARE_PAGE,
  },
  { path: "/w/acme/jobs/new", ready: "New job", controls: 27 },
  { path: "/w/acme/jobs/schedule", ready: "Schedule", controls: 19 },
  {
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "Edit daily_device_stats",
    longReady: /daily_device_stats/,
    controls: 44,
  },
]);
