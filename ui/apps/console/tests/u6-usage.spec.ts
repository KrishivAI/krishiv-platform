// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the usage page and of one budget: see `page-gates.ts`.
import { CAPABILITIES_BUDGETS } from "./stubs";
import { pageGates } from "./page-gates";

const overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS },
};
pageGates([
  { path: "/w/acme/usage", ready: "Usage", controls: 25, part: 'a[href$="/budgets/bud_all"]', overrides },
  {
    path: "/w/acme/usage/budgets/bud_nightly",
    ready: "Nightly project",
    longReady: "Nightly project",
    controls: 14,
    part: "#happened",
    overrides,
  },
]);
