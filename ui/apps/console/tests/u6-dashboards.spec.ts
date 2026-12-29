// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the dashboards pages: see `page-gates.ts`.
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served.ts";
import { HISTORY_PAGE, historyPage, editPage, SALES_PAGE, salesPage } from "./dashboards-stubs";
import { pageGates } from "./page-gates";

pageGates([
  {
    path: "/w/acme/dashboards",
    ready: "Dashboards",
    controls: ACCESS_REQUESTS_SERVED ? 22 : 21,
    overrides: salesPage(),
  },
  {
    path: SALES_PAGE,
    ready: "Sales",
    longReady: "Sales",
    controls: ACCESS_REQUESTS_SERVED ? 37 : 36,
    overrides: salesPage(),
  },
  {
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    longReady: "Sales",
    controls: ACCESS_REQUESTS_SERVED ? 47 : 46,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  {
    path: `${SALES_PAGE}/edit`,
    ready: "Edit Sales",
    longReady: /Sales/,
    controls: ACCESS_REQUESTS_SERVED ? 49 : 48,
    overrides: editPage(),
  },
]);
