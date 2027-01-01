// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the sign-in, setup, invitation and device pages: see `page-gates.ts`.
import { AUTH_METHODS, setupLink } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  // `/` with no workspace to open (with one, it opens it: /w/acme in u6-home.spec.ts): an organization admin's link to Workspaces.
  {
    path: "/",
    ready: "No workspace yet",
    controls: 1,
    overrides: { "GET /api/v1/org/workspaces": { json: { items: [] } } },
  },
  { path: "/login", ready: "Sign in", controls: 2 },
  {
    path: "/login?session=out",
    ready: "Sign in",
    controls: 4,
    overrides: { "GET /api/v1/auth/methods": { json: { ...AUTH_METHODS, oidc: [], passkey: true } } },
  },
  { path: "/login?error=not_added", ready: "You have no access yet", controls: 1 },
  { path: "/enrol", ready: "Add a second step", controls: 2 },
  { path: "/setup/c0de", ready: "Set up Krishiv", controls: 5 },
  {
    path: "/setup/r3c0",
    ready: "Get back into Krishiv",
    controls: 4,
    overrides: { "GET /api/v1/auth/setup/r3c0": { json: { ...setupLink(), kind: "recover" } } },
  },
  { path: "/invite/c0de", ready: "Join Acme", controls: 3 },
  { path: "/device?code=WDJB-MJHT", ready: "Is this you?", controls: 2 },
  {
    path: "/authorize?response_type=code&client_id=c1",
    ready: "Let a program use a workspace as you?",
    controls: 2,
  },
]);
