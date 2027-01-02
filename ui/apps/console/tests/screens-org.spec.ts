// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The pictures of the Admin area: see `page-pictures.ts`.
import { asks, asksTable } from "./people-stubs";
import { mailSet } from "./mail-stubs";
import { NOW } from "./stubs";
import { pagePictures } from "./page-pictures";

pagePictures([
  { name: "org-overview", path: "/org", ready: "Overview", at: NOW },
  { name: "people", path: "/org/people", ready: "People", at: NOW },
  { name: "people-asking", path: "/org/people", ready: "People", at: NOW, overrides: asks() },
  {
    name: "people-decide",
    path: "/org/people",
    ready: "People",
    at: NOW,
    overrides: asksTable(),
    opens: "Decide about the request of Priya Shah",
  },
  { name: "person", path: "/org/people/usr_01jde6x3rgf8xsrbaebxn7q35d", ready: "Priya Shah", at: NOW },
  { name: "teams", path: "/org/teams", ready: "People", at: NOW },
  { name: "team", path: "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b", ready: "data-eng", at: NOW },
  { name: "service-principals", path: "/org/service-principals", ready: "Service accounts", at: NOW },
  {
    name: "service-principal",
    path: "/org/service-principals/sp_01jde6x3rgf8xsrbaebxn7q3aa",
    ready: "ci-deploy",
    at: NOW,
  },
  { name: "agent", path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa", ready: "sales-helper", at: NOW },
  { name: "sign-in", path: "/org/sign-in", ready: "Sign-in", at: NOW },
  { name: "mail", path: "/org/mail", ready: "Email", at: NOW },
  { name: "mail-set", path: "/org/mail", ready: "Email", at: NOW, overrides: mailSet() },
  { name: "workspaces", path: "/org/workspaces", ready: "Workspaces", at: NOW },
  { name: "workspace", path: "/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", ready: "acme", at: NOW },
  { name: "org-settings", path: "/org/settings", ready: "Settings", at: NOW },
  { name: "org-quotas", path: "/org/quotas", ready: "Quotas", at: NOW },
  { name: "flags", path: "/org/flags", ready: "Feature flags", at: NOW },
  { name: "flag", path: "/org/flags/new_editor", ready: "new_editor", at: NOW },
  { name: "org-audit", path: "/org/audit", ready: "Audit log", at: NOW },
  { name: "org-system", path: "/org/system", ready: "System", at: NOW },
  { name: "org-backups", path: "/org/system/backups", ready: "Backups", at: NOW },
]);
