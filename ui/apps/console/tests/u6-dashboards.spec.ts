// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the dashboards pages: see `page-gates.ts`.
import { HISTORY_PAGE, historyPage, editPage, SALES_PAGE, salesPage } from "./dashboards-stubs";
import { pageGates } from "./page-gates";

pageGates([
  {
    path: "/w/acme/dashboards",
    ready: "Dashboards",
    controls: 15,
    overrides: salesPage(),
  },
  {
    path: SALES_PAGE,
    ready: "Sales",
    longReady: "Sales",
    controls: 21,
    overrides: salesPage(),
  },
  {
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    longReady: "Sales",
    controls: 31,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  {
    path: `${SALES_PAGE}?change=1`,
    ready: "Sales",
    longReady: "Sales",
    controls: 41,
    overrides: editPage(),
  },
  {
    path: `${SALES_PAGE}/edit`,
    ready: "Edit Sales",
    longReady: /Sales/,
    controls: 42,
    overrides: editPage(),
  },
]);
