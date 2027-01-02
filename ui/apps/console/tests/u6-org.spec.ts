// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page gates of the Admin area: see `page-gates.ts`.
import { mailSet } from "./mail-stubs";
import { ME } from "./stubs";
import { pageGates } from "./page-gates";

pageGates([
  { path: "/org", ready: "Overview", controls: 24 },
  { path: "/org/people", ready: "People", controls: 15 },
  { path: "/org/people/usr_01jde6x3rgf8xsrbaebxn7q35d", ready: "Priya Shah", longReady: "Priya Shah", controls: 22 },
  { path: "/org/teams", ready: "People", controls: 15 },
  { path: "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b", ready: "data-eng", longReady: "data-eng", controls: 21 },
  { path: "/org/service-principals", ready: "Service accounts", controls: 15 },
  {
    path: "/org/service-principals/sp_01jde6x3rgf8xsrbaebxn7q3aa",
    ready: "ci-deploy",
    longReady: "ci-deploy",
    controls: 25,
  },
  {
    path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa",
    ready: "sales-helper",
    longReady: "sales-helper",
    controls: 17,
  },
  { path: "/org/sign-in", ready: "Sign-in", controls: 19 },
  { path: "/org/mail", ready: "Email", controls: 19, overrides: mailSet() },
  { path: "/org/workspaces", ready: "Workspaces", controls: 11 },
  { path: "/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", ready: "acme", longReady: "acme", controls: 17 },
  { path: "/org/settings", ready: "Settings", controls: 15 },
  { path: "/org/quotas", ready: "Quotas", controls: 11 },
  { path: "/org/flags", ready: "Feature flags", controls: 19 },
  { path: "/org/flags/new_editor", ready: "new_editor", longReady: "new_editor", controls: 16 },
  { path: "/org/audit", ready: "Audit log", controls: 19 },
  { path: "/org/system", ready: "System", controls: 18 },
  { path: "/org/system/backups", ready: "Backups", controls: 12 },
  // The Admin area for anyone but an organization administrator: no frame, one link home. The query only keeps its
  // test titles apart from the Overview's.
  {
    path: "/org?as=member",
    ready: "Not found",
    controls: 1,
    overrides: { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } },
  },
]);
