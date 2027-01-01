// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the dashboards pages: see `page-pictures.ts`.
import { HISTORY_PAGE, historyPage, editPage, SALES_PAGE, salesPage } from "./dashboards-stubs";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "dashboards", path: "/w/acme/dashboards", ready: "Dashboards", at: NOW, overrides: salesPage() },
  { name: "dashboard", path: SALES_PAGE, ready: "Sales", at: NOW, overrides: salesPage() },
  {
    name: "dashboard-history",
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    at: NOW,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  { name: "dashboard-change", path: `${SALES_PAGE}?change=1`, ready: "Sales", at: NOW, overrides: editPage() },
  { name: "dashboard-edit", path: `${SALES_PAGE}/edit`, ready: "Edit Sales", at: NOW, overrides: editPage() },
]);
