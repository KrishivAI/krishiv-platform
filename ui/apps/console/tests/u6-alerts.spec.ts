// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the Activity and alerts pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { alertPages, LATE_PAGE } from "./alerts-stubs";
import { MONITORING_OVERRIDES } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  {
    path: "/w/acme/monitoring",
    ready: "Activity",
    controls: ACCESS_REQUESTS_SERVED ? 21 : 20,
    overrides: MONITORING_OVERRIDES,
  },
  { path: "/w/acme/alerts", ready: "Activity", controls: ACCESS_REQUESTS_SERVED ? 28 : 27, overrides: alertPages() },
  {
    path: "/w/acme/alerts/new",
    ready: "New alert",
    controls: ACCESS_REQUESTS_SERVED ? 26 : 25,
    overrides: alertPages(),
  },
  {
    path: LATE_PAGE,
    ready: "Late orders",
    longReady: /Late orders/,
    controls: ACCESS_REQUESTS_SERVED ? 35 : 34,
    overrides: alertPages({ query_changed: true }, 3),
  },
  {
    path: `${LATE_PAGE}/edit`,
    ready: "Edit Late orders",
    longReady: /Late orders/,
    controls: ACCESS_REQUESTS_SERVED ? 29 : 28,
    overrides: alertPages(),
  },
]);
