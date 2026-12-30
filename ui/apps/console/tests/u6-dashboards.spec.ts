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
    controls: ACCESS_REQUESTS_SERVED ? 17 : 16,
    overrides: salesPage(),
  },
  {
    path: SALES_PAGE,
    ready: "Sales",
    longReady: "Sales",
    controls: ACCESS_REQUESTS_SERVED ? 32 : 31,
    overrides: salesPage(),
  },
  {
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    longReady: "Sales",
    controls: ACCESS_REQUESTS_SERVED ? 42 : 41,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  {
    path: `${SALES_PAGE}/edit`,
    ready: "Edit Sales",
    longReady: /Sales/,
    controls: ACCESS_REQUESTS_SERVED ? 44 : 43,
    overrides: editPage(),
  },
]);
