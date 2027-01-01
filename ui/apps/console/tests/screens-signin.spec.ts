// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the sign-in, setup, invitation and device pages: see `page-pictures.ts`.
import { ERROR } from "./auth-helpers";
import { AUTH_METHODS, NOW, setupLink } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  // `/` with no workspace to open; with one it opens it (workspace-home).
  {
    name: "home",
    path: "/",
    ready: "No workspace yet",
    overrides: { "GET /api/v1/org/workspaces": { json: { items: [] } } },
  },
  { name: "login", path: "/login", ready: "Sign in" },
  // No provider: the form stands there, and the note is that of a session that ended.
  {
    name: "login-password",
    path: "/login?session=out",
    ready: "Sign in",
    overrides: { "GET /api/v1/auth/methods": { json: { ...AUTH_METHODS, oidc: [], passkey: true } } },
  },
  { name: "login-not-added", path: "/login?error=not_added", ready: "You have no access yet" },
  { name: "enrol", path: "/enrol", ready: "Add a second step" },
  {
    name: "setup",
    path: "/setup/c0de",
    ready: "Set up Krishiv",
    at: NOW,
    // The link's expiry is a time of day, so the picture fixes the clock and the expiry (18:17 UTC).
    overrides: { "GET /api/v1/auth/setup/c0de": { json: { ...setupLink(), expires_at: "2026-11-28T18:17:00Z" } } },
  },
  {
    name: "setup-recover",
    path: "/setup/r3c0",
    ready: "Get back into Krishiv",
    at: NOW,
    overrides: {
      "GET /api/v1/auth/setup/r3c0": {
        json: { ...setupLink(), kind: "recover", expires_at: "2026-11-28T18:17:00Z" },
      },
    },
  },
  {
    name: "invite",
    path: "/invite/c0de",
    ready: "Join Acme",
    reads: ["/api/v1/auth/invitations/c0de"],
  },
  {
    name: "invite-gone",
    path: "/invite/c0de",
    ready: "This link no longer works",
    overrides: { "GET /api/v1/auth/invitations/c0de": { status: 404, json: ERROR("not_found") } },
  },
  {
    name: "authorize",
    path: "/authorize?response_type=code&client_id=c1",
    ready: "Let a program use a workspace as you?",
    reads: ["/api/v1/me/client-consent"],
  },
  { name: "device", path: "/device?code=WDJB-MJHT", ready: "Is this you?", at: "2026-11-28T18:22:00Z" },
]);
