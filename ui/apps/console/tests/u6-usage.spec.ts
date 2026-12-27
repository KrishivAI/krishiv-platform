// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the usage and budgets pages: see `page-gates.ts`.
import { CAPABILITIES_BUDGETS } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/w/acme/usage", ready: "Usage", controls: 36, part: ".k-stats" },
  {
    path: "/w/acme/usage/budgets",
    ready: "Budgets",
    controls: 25,
    part: ".bu-grid tbody:nth-of-type(2) .bu-state",
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS } },
  },
]);
