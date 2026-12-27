// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the usage and budgets pages: see `page-pictures.ts`.
import { CAPABILITIES_BUDGETS, NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "usage", path: "/w/acme/usage", ready: "Usage", at: NOW, part: ".k-stats" },
  {
    name: "budgets",
    path: "/w/acme/usage/budgets",
    ready: "Budgets",
    at: NOW,
    part: ".bu-grid tbody:nth-of-type(2) .bu-state",
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS } },
  },
]);
