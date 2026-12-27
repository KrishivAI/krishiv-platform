// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// U6 visual change: every page at 4 widths x 2 themes against the committed pictures in tests/screens/ (a
// difference over 0.2% fails). Runs only in the pinned Playwright image (scripts/e2e-container.sh), so fonts
// are the same on every machine.
import { expect, test } from "@playwright/test";
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import { CONNECTION_SESSIONS_SERVED, FOREIGN_CATALOGS_SERVED, TABLE_LOADS_SERVED } from "../src/lib/catalog/served";
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { BACKUPS_SERVED } from "../src/lib/org/served";
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { alertPages, LATE_PAGE } from "./alerts-stubs";
import { HISTORY_PAGE, historyPage, editPage, SALES_PAGE, salesPage } from "./dashboards-stubs";
import { BUSY_HOME } from "./home-stubs";
import { WORKSPACE_MAINTENANCE_PATH } from "./maintenance-stubs";
import {
  ACCESS_REQUESTS_PAGE,
  APPROVALS_OVERRIDES,
  AUDIT_OVERRIDES,
  CAPABILITIES,
  CAPABILITIES_BUDGETS,
  CAPABILITIES_CREATE_COMPUTE,
  COMPARE_PAGE,
  DROPPED_PAGE,
  EXTERNAL,
  FILES_PAGE,
  SHARED_PAGE,
  lookedUp,
  MONITORING_OVERRIDES,
  NO_VOLUMES,
  SCHEMA_PAGE,
  NOW,
  setupLink,
  stubApi,
  type Overrides,
  METRIC_VIEW_PAGE,
  VOLUME_PAGE,
} from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";
import { TABLE_HEALTH } from "./table-health";
import { TABLE_HISTORY } from "./table-history";

test.skip(!process.env.KRISHIV_SCREENSHOTS, "screenshots run in the pinned container: scripts/e2e-container.sh");

// Before the heading check the test waits for the page's reads, so a slow runner cannot catch a page still loading
// (the assertion's limit is unchanged). A page in the frame (under /w/, /me, /org/) waits for the frame's reads
// (`stubs.settled()`: the caller's name, workspaces, capabilities, version). `reads`: the page's own API reads (the
// invite page shows "You were invited to Krishiv" until its invitation is read).
// `at`: the page clock for pages that show times (the computes stubs are written against NOW).
// A person who may create connections, in a workspace that has none.
const MAY_CONNECT = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
  },
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections": { json: { items: [] } },
};

// `part`: a lazily loaded part of the page (`Lazy`), as a selector of its heading (see u6.spec.ts).
type Screen = {
  name: string;
  path: string;
  ready: string;
  at?: string;
  part?: string;
  reads?: string[];
  overrides?: Overrides;
};
const inFrame = (path: string) => /^\/(w\/|me(\/|$)|org\/)/.test(path);
const PAGES: Screen[] = [
  // `/` with no workspace to open; with one it opens it (workspace-home).
  {
    name: "home",
    path: "/",
    ready: "Krishiv Console",
    overrides: { "GET /api/v1/org/workspaces": { json: { items: [] } } },
  },
  { name: "login", path: "/login", ready: "Sign in" },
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
    ready: "You were added to Acme",
    reads: ["/api/v1/auth/invitations/c0de"],
  },
  {
    name: "authorize",
    path: "/authorize?response_type=code&client_id=c1",
    ready: "Let a program use a workspace as you?",
    reads: ["/api/v1/me/client-consent"],
  },
  { name: "device", path: "/device?code=WDJB-MJHT", ready: "Confirm the sign-in from your terminal" },
  { name: "workspace-home", path: "/w/acme", ready: "Good afternoon, Asha", at: NOW, overrides: BUSY_HOME },
  ...(ONBOARDING_SERVED
    ? [{ name: "workspace-onboarding", path: "/w/acme/onboarding", ready: "Set up with your agent" }]
    : []),
  { name: "computes", path: "/w/acme/computes", ready: "Computes", at: NOW },
  { name: "usage", path: "/w/acme/usage", ready: "Usage", at: NOW, part: ".k-stats" },
  {
    name: "budgets",
    path: "/w/acme/usage/budgets",
    ready: "Budgets",
    at: NOW,
    part: ".bu-grid tbody:nth-of-type(2) .bu-state",
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS } },
  },
  {
    name: "compute-new",
    path: "/w/acme/computes/new",
    ready: "New compute",
    at: NOW,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { name: "compute", path: "/w/acme/computes/etl-m", ready: "etl-m", at: NOW },
  { name: "compute-edit", path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", at: NOW },
  { name: "access", path: "/w/acme/access", ready: "Access", at: NOW },
  { name: "access-groups", path: "/w/acme/access?tab=groups", ready: "Access", at: NOW },
  {
    name: "access-reach-object",
    path: "/w/acme/access?tab=reach&object=table/main.ops.readings",
    ready: "Access",
    at: NOW,
  },
  { name: "access-reach", path: "/w/acme/access?tab=reach", ready: "Access", at: NOW },
  { name: "access-person", path: "/w/acme/access/m-1?object=table/main.ops.readings", ready: "Asha Rao", at: NOW },
  {
    name: "settings",
    path: "/w/acme/settings",
    ready: "Settings",
    at: NOW,
    reads: [WORKSPACE_MAINTENANCE_PATH],
  },
  // Not found until its routes are served (`secrets-unserved.spec.ts`).
  ...(SECRETS_SERVED ? [{ name: "secrets", path: "/w/acme/settings/secrets", ready: "Secrets", at: NOW }] : []),
  { name: "tags", path: "/w/acme/settings/tags", ready: "Tags", at: NOW },
  { name: "tag", path: "/w/acme/settings/tags/tag_level", ready: "sensitivity", at: NOW },
  { name: "approvals", path: "/w/acme/approvals", ready: "Access", at: NOW, overrides: APPROVALS_OVERRIDES },
  { name: "approval", path: `/w/acme/approvals/${WAITING_UPDATE}`, ready: "update_context_item", at: NOW },
  { name: "webhooks", path: "/w/acme/settings/webhooks", ready: "Webhooks", at: NOW },
  // Not found until its routes are served (`compute-policies-unserved.spec.ts`).
  ...(COMPUTE_POLICIES_SERVED
    ? [{ name: "compute-policies", path: "/w/acme/settings/compute-policies", ready: "Compute policies", at: NOW }]
    : []),
  { name: "audit", path: "/w/acme/audit", ready: "Audit", at: NOW, overrides: AUDIT_OVERRIDES },
  { name: "monitoring", path: "/w/acme/monitoring", ready: "Activity", at: NOW, overrides: MONITORING_OVERRIDES },
  { name: "tokens", path: "/me/tokens", ready: "My tokens", at: NOW },
  { name: "profile", path: "/me", ready: "My profile", at: NOW },
  { name: "people", path: "/org/people", ready: "People", at: NOW },
  { name: "person", path: "/org/people/usr_01jde6x3rgf8xsrbaebxn7q35d", ready: "Priya Shah", at: NOW },
  { name: "teams", path: "/org/teams", ready: "Teams", at: NOW },
  { name: "team", path: "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b", ready: "data-eng", at: NOW },
  { name: "service-principals", path: "/org/service-principals", ready: "Service principals", at: NOW },
  {
    name: "service-principal",
    path: "/org/service-principals/sp_01jde6x3rgf8xsrbaebxn7q3aa",
    ready: "ci-deploy",
    at: NOW,
  },
  { name: "agents", path: "/org/agents", ready: "Agents", at: NOW },
  { name: "agent", path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa", ready: "sales-helper", at: NOW },
  { name: "sign-in", path: "/org/sign-in", ready: "Sign-in", at: NOW },
  { name: "workspaces", path: "/org/workspaces", ready: "Workspaces", at: NOW },
  { name: "workspace", path: "/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", ready: "acme", at: NOW },
  { name: "org-settings", path: "/org/settings", ready: "Settings", at: NOW },
  { name: "org-quotas", path: "/org/quotas", ready: "Quotas", at: NOW },
  { name: "flags", path: "/org/flags", ready: "Feature flags", at: NOW },
  { name: "flag", path: "/org/flags/new_editor", ready: "new_editor", at: NOW },
  { name: "org-audit", path: "/org/audit", ready: "Audit", at: NOW },
  { name: "org-system", path: "/org/system", ready: "System health", at: NOW },
  ...(BACKUPS_SERVED ? [{ name: "org-backups", path: "/org/system/backups", ready: "Backups", at: NOW }] : []),
  { name: "sql", path: "/w/acme/sql", ready: "SQL editor" },
  { name: "catalog", path: "/w/acme/catalog", ready: "Catalog", at: NOW },
  {
    name: "catalog-schema",
    path: "/w/acme/catalog/main/sales",
    ready: "sales",
    at: NOW,
    part: "table",
    overrides: SCHEMA_PAGE,
  },
  {
    name: "catalog-table",
    path: "/w/acme/catalog/main/sales/order",
    ready: "order",
    at: NOW,
    overrides: lookedUp("tbl_order", "table", "main.sales.order"),
  },
  {
    name: "catalog-table-history",
    path: "/w/acme/catalog/main/sales/order?tab=history",
    ready: "order",
    at: NOW,
    part: ".db-plot svg",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY },
  },
  {
    name: "catalog-table-health",
    path: "/w/acme/catalog/main/sales/order?tab=health",
    ready: "order",
    at: NOW,
    part: "table[aria-labelledby=h-reasons]",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HEALTH },
  },
  {
    name: "catalog-metric-view",
    path: "/w/acme/catalog/main/sales/sales_metrics?tab=definition",
    ready: "sales_metrics",
    at: NOW,
    part: "table[aria-labelledby=mv-measures]",
    overrides: METRIC_VIEW_PAGE,
  },
  {
    name: "catalog-files",
    path: "/w/acme/catalog/main/raw/landing",
    ready: "landing",
    at: NOW,
    part: ".o-panel input[type=file]",
    overrides: VOLUME_PAGE,
  },
  {
    name: "files",
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    at: NOW,
    part: ".fp-files input[type=file]",
    overrides: FILES_PAGE,
  },
  {
    name: "files-shared",
    path: "/w/acme/files/shared-with-me",
    ready: "Shared",
    at: NOW,
    overrides: SHARED_PAGE,
  },
  ...(ACCESS_REQUESTS_SERVED
    ? [
        {
          name: "access-requests",
          path: "/w/acme/access?tab=requests",
          ready: "Access",
          at: NOW,
          overrides: ACCESS_REQUESTS_PAGE,
        },
      ]
    : []),
  { name: "files-empty", path: "/w/acme/files", ready: "Files", at: NOW, part: ".k-empty", overrides: NO_VOLUMES },
  {
    name: "catalog-deleted",
    path: "/w/acme/catalog/__deleted",
    ready: "Recently deleted",
    at: NOW,
    overrides: DROPPED_PAGE,
  },
  ...(TABLE_LOADS_SERVED
    ? [{ name: "catalog-new-table", path: "/w/acme/catalog/__new-table", ready: "Load data", at: NOW }]
    : []),
  {
    name: "catalog-connect-kinds",
    path: "/w/acme/catalog/__connect",
    ready: FOREIGN_CATALOGS_SERVED ? "Register a database" : "New connection",
    at: NOW,
    part: ".x-kinds",
    overrides: MAY_CONNECT,
  },
  {
    name: "catalog-connect-new",
    path: "/w/acme/catalog/__connect?kind=postgres",
    ready: "New Postgres connection",
    at: NOW,
    part: "[id$='-secret_refs.password']",
    overrides: MAY_CONNECT,
  },
  {
    name: "catalog-connect",
    path: "/w/acme/catalog/__connect?connection=con_crm",
    ready: "Register a database",
    at: NOW,
    part: "[id$='-schemas']",
    overrides: EXTERNAL,
  },
  {
    name: "catalog-connection",
    path: "/w/acme/catalog/__connections/con_crm",
    ready: "crm_pg",
    at: NOW,
    part: CONNECTION_SESSIONS_SERVED ? "table" : "h1",
    overrides: EXTERNAL,
  },
  {
    name: "catalog-connection-edit",
    path: "/w/acme/catalog/__connections/con_crm/edit",
    ready: "Edit crm_pg",
    at: NOW,
    part: "[id$='-options.host']",
    overrides: EXTERNAL,
  },
  { name: "jobs", path: "/w/acme/jobs", ready: "Jobs", at: NOW },
  { name: "job", path: "/w/acme/jobs/daily_device_stats", ready: "daily_device_stats", at: NOW },
  { name: "run", path: "/w/acme/jobs/daily_device_stats/runs/run_212", ready: "Run run_212", at: NOW },
  {
    name: "job-compare",
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    at: NOW,
    part: ".jc-pick",
    overrides: COMPARE_PAGE,
  },
  { name: "job-new", path: "/w/acme/jobs/new", ready: "New job", at: NOW },
  { name: "jobs-schedule", path: "/w/acme/jobs/schedule", ready: "Schedule", at: NOW },
  {
    name: "job-edit",
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "Edit daily_device_stats",
    at: NOW,
    // The schedule's next five runs are asked for a moment after the form shows.
    reads: ["/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/jobs/fires/preview"],
  },
  { name: "notebook", path: "/w/acme/notebooks/fil_01jf0nbdaily", ready: "late devices" },
  { name: "dashboards", path: "/w/acme/dashboards", ready: "Dashboards", at: NOW, overrides: salesPage() },
  { name: "dashboard", path: SALES_PAGE, ready: "Sales", at: NOW, overrides: salesPage() },
  {
    name: "dashboard-history",
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    at: NOW,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  { name: "dashboard-edit", path: `${SALES_PAGE}/edit`, ready: "Edit Sales", at: NOW, overrides: editPage() },
  { name: "alerts", path: "/w/acme/alerts", ready: "Activity", at: NOW, overrides: alertPages() },
  { name: "alert", path: LATE_PAGE, ready: "Late orders", at: NOW, overrides: alertPages({ query_changed: true }, 3) },
  { name: "alert-edit", path: `${LATE_PAGE}/edit`, ready: "Edit Late orders", at: NOW, overrides: alertPages() },
  { name: "projects", path: "/w/acme/projects", ready: "Projects", at: NOW },
  { name: "project-target", path: "/w/acme/projects/sales/targets/prod", ready: "sales, target prod", at: NOW },
  {
    name: "project-deployment",
    path: "/w/acme/projects/sales/targets/prod/deployments/pdep_3",
    ready: "Deployment c3c3c3c3c3c3",
    at: NOW,
  },
  ...(DRIFT_SERVED
    ? [
        {
          name: "project-drift",
          path: "/w/acme/projects/sales/targets/prod/drift",
          ready: "Changes outside the project",
          at: NOW,
        },
      ]
    : []),
];

for (const { name, path, ready, at, part, reads = [], overrides } of PAGES) {
  for (const theme of ["light", "dark"] as const) {
    for (const width of [390, 768, 1024, 1440]) {
      test.describe(`${name} ${theme} ${width}`, () => {
        test.use({ viewport: { width, height: 900 }, colorScheme: theme });
        test("matches its picture", async ({ page }) => {
          if (at) await page.clock.setFixedTime(new Date(at));
          const stubs = await stubApi(page, overrides);
          const answered = reads.map((read) => page.waitForResponse((r) => new URL(r.url()).pathname === read));
          await page.goto(path);
          await Promise.all(answered);
          if (inFrame(path)) await stubs.settled();
          await expect(page.getByRole("heading", { level: 1 })).toHaveText(ready);
          if (part) await expect(page.locator(part)).toBeVisible();
          await stubs.idle();
          await expect(page).toHaveScreenshot(`${name}-${theme}-${width}.png`, {
            fullPage: true,
            maxDiffPixelRatio: 0.002,
          });
        });
      });
    }
  }
}
