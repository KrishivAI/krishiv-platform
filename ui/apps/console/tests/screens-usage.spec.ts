// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the usage page and of one budget: see `page-pictures.ts`.
import { CAPABILITIES_BUDGETS, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

const overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS },
};
pagePictures([
  {
    name: "usage",
    path: "/w/acme/usage",
    ready: "Usage",
    at: NOW,
    part: 'a[href$="/budgets/bud_all"]',
    overrides,
  },
  {
    name: "budgets",
    path: "/w/acme/usage/budgets/bud_nightly",
    ready: "Nightly project",
    at: NOW,
    part: "#happened",
    overrides,
  },
]);
