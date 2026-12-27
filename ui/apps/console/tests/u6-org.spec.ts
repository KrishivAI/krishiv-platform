// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the Admin area: see `page-gates.ts`.
import { BACKUPS_SERVED } from "../src/lib/org/served";
import { ME } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/org", ready: "Overview", controls: 32 },
  { path: "/org/people", ready: "People", controls: 31 },
  { path: "/org/people/usr_01jde6x3rgf8xsrbaebxn7q35d", ready: "Priya Shah", longReady: "Priya Shah", controls: 22 },
  { path: "/org/teams", ready: "Teams", controls: 24 },
  { path: "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b", ready: "data-eng", longReady: "data-eng", controls: 27 },
  { path: "/org/service-principals", ready: "Service principals", controls: 22 },
  {
    path: "/org/service-principals/sp_01jde6x3rgf8xsrbaebxn7q3aa",
    ready: "ci-deploy",
    longReady: "ci-deploy",
    controls: 27,
  },
  { path: "/org/agents", ready: "Agents", controls: 25 },
  {
    path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa",
    ready: "sales-helper",
    longReady: "sales-helper",
    controls: 21,
  },
  {
    // The credentials are on a tab of their own.
    path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa?tab=credentials",
    ready: "sales-helper",
    longReady: "sales-helper",
    controls: 25,
    part: ".k-grid--cards td button",
  },
  { path: "/org/sign-in", ready: "Sign-in", controls: 27 },
  { path: "/org/workspaces", ready: "Workspaces", controls: 19 },
  { path: "/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", ready: "acme", longReady: "acme", controls: 24 },
  { path: "/org/settings", ready: "Settings", controls: 23 },
  { path: "/org/quotas", ready: "Quotas", controls: 19 },
  { path: "/org/flags", ready: "Feature flags", controls: 27 },
  { path: "/org/flags/new_editor", ready: "new_editor", longReady: "new_editor", controls: 24 },
  { path: "/org/audit", ready: "Audit", controls: 33 },
  { path: "/org/system", ready: "System health", controls: BACKUPS_SERVED ? 20 : 19 },
  ...(BACKUPS_SERVED ? [{ path: "/org/system/backups", ready: "Backups", controls: 26 }] : []),
  // The Admin area for anyone but an organization administrator: no frame, one link home. The query only keeps its
  // test titles apart from the Overview's.
  {
    path: "/org?as=member",
    ready: "Not found",
    controls: 1,
    overrides: { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } },
  },
]);
