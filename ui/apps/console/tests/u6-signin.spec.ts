// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the sign-in, setup, invitation and device pages: see `page-gates.ts`.
import { setupLink } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  // `/` with no workspace to open (with one, it opens it: /w/acme in u6-home.spec.ts): an organization admin's link to Workspaces.
  {
    path: "/",
    ready: "No workspace yet",
    controls: 1,
    overrides: { "GET /api/v1/org/workspaces": { json: { items: [] } } },
  },
  { path: "/login", ready: "Sign in", controls: 4 },
  { path: "/setup/c0de", ready: "Set up Krishiv", controls: 8 },
  {
    path: "/setup/r3c0",
    ready: "Get back into Krishiv",
    controls: 6,
    overrides: { "GET /api/v1/auth/setup/r3c0": { json: { ...setupLink(), kind: "recover" } } },
  },
  { path: "/invite/c0de", ready: "You were added to Acme", controls: 5 },
  { path: "/device?code=WDJB-MJHT", ready: "Confirm the sign-in from your terminal", controls: 2 },
  {
    path: "/authorize?response_type=code&client_id=c1",
    ready: "Let a program use a workspace as you?",
    controls: 2,
  },
]);
