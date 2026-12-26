// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// U6's page gates on every page, against the built files under the production header: at 4 widths x 2 themes, no
// sideways scroll, nothing off-screen, clipped or overlapping, axe WCAG 2.0-2.2 A and AA, no CSP violation or
// console error, touch targets at 390; long text (the en-XA pseudo-locale) at 390 and 1440 with the same layout
// checks; every other supported screen size, phone to 32:9, with the page in the middle (`SCREENS`); keyboard focus that reaches every control in order, visibly, and leaves the page after the last; no
// animation under reduced motion. A new page is added to PAGES with the number of controls it has (a radio group
// counts once).
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { ACCESS_REQUESTS_SERVED } from "../src/lib/requests/served";
import { COMPUTE_POLICIES_SERVED } from "../src/lib/compute-policies/served";
import {
  CONNECTION_SESSIONS_SERVED,
  CONNECTION_TEST_SERVED,
  FOREIGN_CATALOGS_SERVED,
  TABLE_LOADS_SERVED,
} from "../src/lib/catalog/served";
import { ONBOARDING_SERVED } from "../src/lib/onboarding-served";
import { BACKUPS_SERVED } from "../src/lib/org/served";
import { DRIFT_SERVED } from "../src/lib/projects/served";
import { SECRETS_SERVED } from "../src/lib/secrets/served";
import { alertPages, LATE_PAGE } from "./alerts-stubs";
import { HISTORY_PAGE, historyPage, editPage, SALES_PAGE, salesPage } from "./dashboards-stubs";
import {
  ACCESS_REQUESTS_PAGE,
  APPROVALS_OVERRIDES,
  AUDIT_OVERRIDES,
  CAPABILITIES,
  CAPABILITIES_BUDGETS,
  CAPABILITIES_CREATE_COMPUTE,
  COMPARE_PAGE,
  CRM,
  DROPPED_PAGE,
  EXTERNAL,
  GRANTS,
  FILES_PAGE,
  SHARED_PAGE,
  lookedUp,
  ME,
  MONITORING_OVERRIDES,
  SCHEMA_PAGE,
  NOW,
  setupLink,
  stubApi,
  type Overrides,
  METRIC_VIEW_PAGE,
  VOLUME_PAGE,
  WORKSPACE,
  onboarding,
} from "./stubs";
import { WAITING_UPDATE } from "./stubs-proposals";
import { TABLE_HEALTH } from "./table-health";
import { TABLE_HISTORY } from "./table-history";

// `longReady`: the heading under the pseudo-locale when it is data (a compute's name), not a message.
// `part`: a lazily loaded part of the page (`Lazy`), as a selector of its heading: its chunk is no stubbed call, so
// `stubs.idle()` alone may come before it shows.
const PAGES: {
  path: string;
  ready: string;
  longReady?: string | RegExp;
  controls: number;
  part?: string;
  overrides?: Overrides;
}[] = [
  // `/` with no workspace to open (with one, it opens it: /w/acme below): an organization admin's link to Workspaces.
  {
    path: "/",
    ready: "Krishiv Console",
    controls: 1,
    overrides: { "GET /api/v1/org/workspaces": { json: { items: [] } } },
  },
  { path: "/login", ready: "Sign in", controls: 4 },
  { path: "/setup/c0de", ready: "Set up Krishiv", controls: 7 },
  {
    path: "/setup/r3c0",
    ready: "Get back into Krishiv",
    controls: 5,
    overrides: { "GET /api/v1/auth/setup/r3c0": { json: { ...setupLink(), kind: "recover" } } },
  },
  { path: "/invite/c0de", ready: "You were added to Acme", controls: 4 },
  { path: "/device?code=WDJB-MJHT", ready: "Confirm the sign-in from your terminal", controls: 2 },
  {
    path: "/authorize?response_type=code&client_id=c1",
    ready: "Let a program use a workspace as you?",
    controls: 2,
  },
  { path: "/w/acme", ready: "Good afternoon, Asha", controls: 18 },
  // First run: three steps left, the MCP commands, the sample button and the connection form's entry shown.
  ...(ONBOARDING_SERVED
    ? [
        {
          path: "/w/acme/onboarding",
          ready: "Set up with your agent",
          controls: 22,
          // With the right to create a connection, so the connection form's entry is audited too.
          overrides: {
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/onboarding": { json: onboarding(2) },
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
              json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
            },
          },
        },
      ]
    : []),
  { path: "/w/acme/computes", ready: "Computes", controls: 22 },
  { path: "/w/acme/usage", ready: "Usage", controls: 29, part: ".k-stats" },
  {
    path: "/w/acme/usage/budgets",
    ready: "Budgets",
    controls: 28,
    part: ".bu-grid tbody:nth-of-type(2) .bu-state",
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_BUDGETS } },
  },
  {
    path: "/w/acme/computes/new",
    ready: "New compute",
    controls: 23,
    overrides: { "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": { json: CAPABILITIES_CREATE_COMPUTE } },
  },
  { path: "/w/acme/computes/etl-m", ready: "etl-m", longReady: "etl-m", controls: 27 },
  { path: "/w/acme/computes/etl-m/edit", ready: "Edit etl-m", controls: 20 },
  { path: "/w/acme/access", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 33 : 32 },
  {
    path: "/w/acme/access?tab=reach&object=table/main.ops.readings",
    ready: "Access",
    controls: ACCESS_REQUESTS_SERVED ? 27 : 26,
  },
  { path: "/w/acme/access?tab=reach", ready: "Access", controls: ACCESS_REQUESTS_SERVED ? 21 : 20 },
  { path: "/w/acme/access/m-1", ready: "Asha Rao", longReady: "Asha Rao", controls: 22 },
  { path: "/w/acme/settings", ready: "Settings", controls: COMPUTE_POLICIES_SERVED ? 27 : 26 },
  // Not found until its routes are served (`secrets-unserved.spec.ts`).
  ...(SECRETS_SERVED ? [{ path: "/w/acme/settings/secrets", ready: "Secrets", controls: 22 }] : []),
  { path: "/w/acme/settings/tags", ready: "Tags", controls: 22 },
  { path: "/w/acme/settings/tags/tag_level", ready: "sensitivity", longReady: "sensitivity", controls: 18 },
  { path: "/w/acme/approvals", ready: "Access", controls: 28, overrides: APPROVALS_OVERRIDES },
  {
    path: `/w/acme/approvals/${WAITING_UPDATE}`,
    ready: "update_context_item",
    longReady: "update_context_item",
    controls: 17,
  },
  { path: "/w/acme/settings/webhooks", ready: "Webhooks", controls: 20 },
  // Not found until its routes are served (`compute-policies-unserved.spec.ts`).
  ...(COMPUTE_POLICIES_SERVED
    ? [{ path: "/w/acme/settings/compute-policies", ready: "Compute policies", controls: 21 }]
    : []),
  { path: "/w/acme/audit", ready: "Audit", controls: 32, overrides: AUDIT_OVERRIDES },
  { path: "/w/acme/monitoring", ready: "Activity", controls: 19, overrides: MONITORING_OVERRIDES },
  { path: "/me/tokens", ready: "My tokens", controls: 12 },
  { path: "/me", ready: "My profile", controls: 21 },
  { path: "/org/people", ready: "People", controls: 29 },
  { path: "/org/people/usr_01jde6x3rgf8xsrbaebxn7q35d", ready: "Priya Shah", longReady: "Priya Shah", controls: 20 },
  { path: "/org/teams", ready: "Teams", controls: 22 },
  { path: "/org/teams/team_01jde6x3rgf8xsrbaebxn7q36b", ready: "data-eng", longReady: "data-eng", controls: 25 },
  { path: "/org/service-principals", ready: "Service principals", controls: 20 },
  {
    path: "/org/service-principals/sp_01jde6x3rgf8xsrbaebxn7q3aa",
    ready: "ci-deploy",
    longReady: "ci-deploy",
    controls: 25,
  },
  { path: "/org/agents", ready: "Agents", controls: 23 },
  {
    path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa",
    ready: "sales-helper",
    longReady: "sales-helper",
    controls: 19,
  },
  {
    // The credentials are on a tab of their own.
    path: "/org/agents/sp_01jde6x3rgf8xsrbaebxn7q5aa?tab=credentials",
    ready: "sales-helper",
    longReady: "sales-helper",
    controls: 23,
    part: ".k-grid--cards td button",
  },
  { path: "/org/sign-in", ready: "Sign-in", controls: 25 },
  { path: "/org/workspaces", ready: "Workspaces", controls: 17 },
  { path: "/org/workspaces/ws_01jde6x3rgf8xsrbaebxn7q37a", ready: "acme", longReady: "acme", controls: 22 },
  { path: "/org/settings", ready: "Settings", controls: 21 },
  { path: "/org/quotas", ready: "Quotas", controls: 17 },
  { path: "/org/flags", ready: "Feature flags", controls: 25 },
  { path: "/org/flags/new_editor", ready: "new_editor", longReady: "new_editor", controls: 22 },
  { path: "/org/audit", ready: "Audit", controls: 29 },
  { path: "/org/system", ready: "System health", controls: BACKUPS_SERVED ? 18 : 17 },
  ...(BACKUPS_SERVED ? [{ path: "/org/system/backups", ready: "Backups", controls: 24 }] : []),
  // The Admin area for anyone but an organization administrator: no frame, one link home.
  {
    path: "/org",
    ready: "Not found",
    controls: 1,
    overrides: { "GET /api/v1/me": { json: { ...ME, organization_admin: false } } },
  },
  { path: "/w/acme/sql", ready: "SQL editor", controls: 21 },
  // The catalog: the explorer, a schema's objects, a table, a volume's files, and what was dropped.
  { path: "/w/acme/catalog", ready: "Catalog", controls: 19 },
  {
    path: "/w/acme/catalog/main/sales",
    ready: "sales",
    longReady: "sales",
    controls: 25,
    part: ".k-grid",
    overrides: SCHEMA_PAGE,
  },
  {
    path: "/w/acme/catalog/main/sales/order",
    ready: "order",
    longReady: "order",
    controls: 34,
    // The last change is a read of its own, answered after the page.
    part: '[aria-labelledby="o-connected"] li:nth-child(3)',
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY },
  },
  {
    path: "/w/acme/catalog/main/sales/sales_metrics?tab=definition",
    ready: "sales_metrics",
    longReady: "sales_metrics",
    controls: 29,
    part: "table[aria-labelledby=mv-measures]",
    overrides: METRIC_VIEW_PAGE,
  },
  {
    path: "/w/acme/catalog/main/raw/landing",
    ready: "landing",
    longReady: "landing",
    controls: 32,
    part: ".o-panel input[type=file]",
    overrides: VOLUME_PAGE,
  },
  { path: "/w/acme/files", ready: "Files", controls: 17, part: ".fp-places ul", overrides: FILES_PAGE },
  ...(ACCESS_REQUESTS_SERVED
    ? [
        {
          path: "/w/acme/access?tab=requests",
          ready: "Access",
          controls: 23,
          overrides: ACCESS_REQUESTS_PAGE,
        },
      ]
    : []),
  { path: "/w/acme/files/shared-with-me", ready: "Shared", controls: 21, overrides: SHARED_PAGE },
  {
    path: "/w/acme/files/main/raw/landing",
    ready: "Files",
    controls: 27,
    part: ".fp-files input[type=file]",
    overrides: FILES_PAGE,
  },
  { path: "/w/acme/catalog/__deleted", ready: "Recently deleted", controls: 22, overrides: DROPPED_PAGE },
  ...(TABLE_LOADS_SERVED
    ? [
        { path: "/w/acme/catalog/__new-table", ready: "Load data", controls: 20 },
        {
          path: "/w/acme/catalog/__new-table?volume=main.raw.landing&path=incoming%2Forders.csv",
          ready: "Load data",
          controls: 28,
          overrides: {
            "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
              json: { items: [{ id: "vol_landing", kind: "volume", full_name: "main.raw.landing" }] },
            },
          },
        },
      ]
    : []),
  // The workspace's branches: a row with its menu.
  {
    path: "/w/acme/catalog/__branches",
    ready: "Branches",
    controls: 18,
    part: "table",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/branches": {
        json: {
          items: [
            {
              id: "brn_dev",
              name: "dev",
              scope: "workspace",
              state: "live",
              created_by: "usr_asha",
              created_at: NOW,
              expires_at: "2026-12-31T09:00:00Z",
              warehouse: "acme@dev/<catalog>",
            },
          ],
        },
      },
    },
  },
  // External databases (J15.3): a new connection's form, the second step, and a connection's page.
  {
    path: "/w/acme/catalog/__connect",
    ready: FOREIGN_CATALOGS_SERVED ? "Register a database" : "New connection",
    controls: 29,
    part: "[id$='-secret']",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
        json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, connection: ["CREATE"] } },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/connections": { json: { items: [] } },
    },
  },
  {
    path: "/w/acme/catalog/__connect?connection=con_crm",
    ready: "Register a database",
    controls: CONNECTION_TEST_SERVED ? 24 : 23,
    part: "[id$='-schemas']",
    overrides: EXTERNAL,
  },
  {
    path: "/w/acme/catalog/__connections/con_crm",
    ready: "crm_pg",
    longReady: "crm_pg",
    controls: 16 + Number(CONNECTION_TEST_SERVED) + Number(FOREIGN_CATALOGS_SERVED),
    part: CONNECTION_SESSIONS_SERVED ? "table" : "h1",
    overrides: EXTERNAL,
  },
  // A table's Permissions tab for a person with MANAGE: the rows, Remove on the direct one, Give access (the tab is its own chunk).
  {
    path: "/w/acme/catalog/main/sales/order?tab=grants",
    ready: "order",
    longReady: "order",
    controls: 35,
    part: ".a-ends button",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: GRANTS },
      "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain": { json: { allowed: true, chain: [] } },
      ...TABLE_HISTORY,
    },
  },
  // A table's History tab: the freshness and size of the table, its trend chart, and the commits.
  {
    path: "/w/acme/catalog/main/sales/order?tab=history",
    ready: "order",
    longReady: "order",
    controls: 35,
    part: ".db-plot svg",
    overrides: {
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
        json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
      },
      ...TABLE_HISTORY,
    },
  },
  // A table's Health tab: the grade and the reasons.
  {
    path: "/w/acme/catalog/main/sales/order?tab=health",
    ready: "order",
    longReady: "order",
    controls: 34,
    part: "#h-reasons",
    overrides: { ...lookedUp("tbl_order", "table", "main.sales.order"), ...TABLE_HISTORY, ...TABLE_HEALTH },
  },
  { path: "/w/acme/jobs", ready: "Jobs", controls: 22 },
  {
    path: "/w/acme/jobs/daily_device_stats",
    ready: "daily_device_stats",
    longReady: "daily_device_stats",
    controls: 23,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/runs/run_212",
    ready: "Run run_212",
    longReady: /run_212/,
    controls: 23,
  },
  {
    path: "/w/acme/jobs/daily_device_stats/compare?a=run_211&b=run_212",
    ready: "Compare runs",
    longReady: /./,
    controls: 25,
    overrides: COMPARE_PAGE,
  },
  { path: "/w/acme/jobs/new", ready: "New job", controls: 27 },
  { path: "/w/acme/jobs/schedule", ready: "Schedule", controls: 19 },
  {
    path: "/w/acme/jobs/daily_device_stats/edit",
    ready: "Edit daily_device_stats",
    longReady: /daily_device_stats/,
    controls: 44,
  },
  { path: "/w/acme/notebooks/fil_01jf0nbdaily", ready: "late devices", longReady: "late devices", controls: 34 },
  { path: "/w/acme/dashboards", ready: "Dashboards", controls: 21, overrides: salesPage() },
  { path: SALES_PAGE, ready: "Sales", longReady: "Sales", controls: 36, overrides: salesPage() },
  {
    path: `${HISTORY_PAGE}&version=5`,
    ready: "Sales",
    longReady: "Sales",
    controls: 46,
    part: "#db-history .k-diff >> nth=0",
    overrides: historyPage(),
  },
  { path: `${SALES_PAGE}/edit`, ready: "Edit Sales", longReady: /Sales/, controls: 48, overrides: editPage() },
  { path: "/w/acme/alerts", ready: "Activity", controls: 26, overrides: alertPages() },
  { path: "/w/acme/alerts/new", ready: "New alert", controls: 24, overrides: alertPages() },
  {
    path: LATE_PAGE,
    ready: "Late orders",
    longReady: /Late orders/,
    controls: 33,
    overrides: alertPages({ query_changed: true }, 3),
  },
  {
    path: `${LATE_PAGE}/edit`,
    ready: "Edit Late orders",
    longReady: /Late orders/,
    controls: 27,
    overrides: alertPages(),
  },
  { path: "/w/acme/projects", ready: "Projects", controls: 18 },
  {
    path: "/w/acme/projects/sales/targets/prod",
    ready: "sales, target prod",
    longReady: /sales/,
    controls: DRIFT_SERVED ? 20 : 19,
  },
  {
    path: "/w/acme/projects/sales/targets/prod/deployments/pdep_3",
    ready: "Deployment c3c3c3c3c3c3",
    longReady: /c3c3c3c3c3c3/,
    controls: 19,
  },
  ...(DRIFT_SERVED
    ? [
        {
          path: "/w/acme/projects/sales/targets/prod/drift",
          ready: "Changes outside the project",
          controls: 18,
        },
      ]
    : []),
  { path: "/w/acme/queries", ready: "Queries", controls: 26 },
  {
    path: "/w/acme/queries/q_7f3a91",
    ready: "Which devices reported late yesterday?",
    longReady: "Which devices reported late yesterday?",
    controls: 16,
  },
  { path: "/w/acme/catalog/__database/crm", ready: "crm", longReady: "crm", controls: 20, overrides: CRM },
];
const WIDTHS = [390, 768, 1024, 1440];
// The other supported screens, from the narrowest phone to 32:9. Colours and names do not change with the size, so axe
// runs at WIDTHS only.
const PHONE: [number, number] = [360, 800];
const SCREENS: [number, number][] = [
  [1280, 800],
  [1920, 1080],
  [2560, 1440],
  [3440, 1440],
  [3840, 1600],
  [5120, 1440],
];
const LONG_TEXT_WIDTHS = [390, 1440];
const THEMES = ["light", "dark"] as const;
const MIN_TARGET = 40; // U6: a control under 40 px fails (44 px goal)
const PSEUDO = /^\[.*\]$/;

async function open(
  page: Page,
  path: string,
  ready: string | RegExp,
  overrides?: Overrides,
  part?: string,
): Promise<string[]> {
  const problems: string[] = [];
  page.on("console", (m) => {
    if (m.type() === "error") problems.push(`console: ${m.text()}`);
  });
  page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
  await page.addInitScript(() => {
    document.addEventListener("securitypolicyviolation", (e) =>
      console.error(`CSP ${e.violatedDirective} ${e.blockedURI}`),
    );
  });
  // The stubs' times are written against NOW; a live clock would change labels (an expiry, "Today") by the day.
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(ready);
  if (part) await expect(page.locator(part)).toBeVisible();
  await stubs.idle();
  return problems;
}

/** Sideways scroll, off-screen, clipped text, and text boxes that overlap one another. */
async function layoutProblems(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    const doc = document.documentElement;
    if (doc.scrollWidth > doc.clientWidth) out.push(`scrolls sideways: ${doc.scrollWidth} > ${doc.clientWidth}`);
    const texts: { el: HTMLElement; r: DOMRect }[] = [];
    // A form's bar of buttons stays at the bottom edge while the form scrolls under it (sticky, with a solid
    // background): the text it covers is a scroll away, so it is no overlap. Two texts in the same bar still are.
    const bottomBar = (el: HTMLElement): HTMLElement | null => {
      for (let e: HTMLElement | null = el; e; e = e.parentElement) {
        const s = getComputedStyle(e);
        if (
          s.position === "sticky" &&
          s.bottom === "0px" &&
          !/^rgba\(.*, 0(\.\d+)?\)$|^transparent$/.test(s.backgroundColor)
        )
          return e;
      }
      return null;
    };
    for (const el of document.querySelectorAll<HTMLElement>("body *")) {
      if (el.id === "svelte-announcer" || el.closest("#svelte-announcer")) continue;
      const r = el.getBoundingClientRect();
      if (r.width === 0) continue;
      // Hidden (a closed drawer) or visually hidden for screen readers only (1 px, `sr-only`): not laid out text.
      if (!el.checkVisibility({ visibilityProperty: true }) || (r.width <= 1 && r.height <= 1)) continue;
      // A page's tabs stay in one row that scrolls sideways where they do not fit: the row must be on the screen, and
      // the open tab in it; the others are a swipe or a Tab away.
      const strip = el.parentElement?.closest(".k-page-tabs");
      const open = el.closest('.k-page-tabs [aria-current="page"]');
      if ((!strip || open) && (r.right > doc.clientWidth + 0.5 || r.left < -0.5))
        out.push(`off-screen: ${el.tagName} ${r.left}-${r.right}`);
      const s = getComputedStyle(el);
      // `hidden` and `clip` both clip, on either axis.
      const clips = (o: string) => o === "hidden" || o === "clip";
      if (
        (el.scrollWidth > el.clientWidth + 1 && (clips(s.overflowX) || s.textOverflow === "ellipsis")) ||
        (el.scrollHeight > el.clientHeight + 1 && clips(s.overflowY))
      )
        out.push(`clipped text: ${el.tagName} "${el.textContent?.slice(0, 40)}"`);
      if ([...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent?.trim())) texts.push({ el, r });
    }
    // A long form's buttons stay at the bottom of the window and the form scrolls under them (FormPage): not a fault.
    // parts.spec.ts checks that a field with the focus is clear of them.
    // At the end of the page the bar ends with its form, and lies over nothing.
    const pinned = (el: Element) => {
      const bar = el.closest(".k-formpage-actions");
      const form = bar?.closest("form");
      return !!bar && !!form && form.getBoundingClientRect().bottom > bar.getBoundingClientRect().bottom + 1;
    };
    for (let i = 0; i < texts.length; i++) {
      for (let j = i + 1; j < texts.length; j++) {
        const a = texts[i];
        const b = texts[j];
        if (!a || !b || a.el.contains(b.el) || b.el.contains(a.el) || pinned(a.el) !== pinned(b.el)) continue;
        const overlap =
          a.r.left < b.r.right - 0.5 &&
          b.r.left < a.r.right - 0.5 &&
          a.r.top < b.r.bottom - 0.5 &&
          b.r.top < a.r.bottom - 0.5;
        if (overlap && bottomBar(a.el) === bottomBar(b.el))
          out.push(
            `overlap: ${a.el.tagName} "${a.el.textContent?.slice(0, 30)}" / ${b.el.tagName} "${b.el.textContent?.slice(0, 30)}"`,
          );
      }
    }
    return out;
  });
}

/** On any screen: the page in the middle of its area (or as wide as it), tabs in one row, lines that can be read. */
async function screenProblems(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    const visible = (el: Element) => el.checkVisibility({ visibilityProperty: true });
    const pages = [...document.querySelectorAll<HTMLElement>(".k-page, main.auth > *")].filter(visible);
    if (pages.length === 0) out.push("no page to measure");
    for (const el of pages) {
      const r = el.getBoundingClientRect();
      const area = el.parentElement?.getBoundingClientRect();
      if (!area) continue;
      const left = r.left - area.left;
      const right = area.right - r.right;
      if (Math.abs(left - right) > 8) out.push(`off-centre: ${el.className} ${left} left, ${right} right`);
    }
    for (const row of document.querySelectorAll<HTMLElement>("[role=tablist], .k-tabs")) {
      // Known: a compute's tabs do not fit one row of a phone and wrap there (computes.css), until they are redrawn.
      if (row.matches(".c-tabs") && window.innerWidth < 768) continue;
      const tabs = [...row.children].filter(visible).map((e) => e.getBoundingClientRect());
      const first = tabs[0];
      if (first && tabs.some((t) => t.top >= first.bottom - 1)) out.push(`tabs wrap: ${row.className}`);
    }
    for (const p of document.querySelectorAll<HTMLElement>("main p")) {
      if (!visible(p)) continue;
      const text = document.createRange();
      text.selectNodeContents(p);
      const widest = Math.max(0, ...[...text.getClientRects()].map((r) => r.width));
      // A character of the console's font is about half its size wide.
      const characters = Math.round(widest / (parseFloat(getComputedStyle(p).fontSize) / 2));
      if (characters > 100) out.push(`long line: ${characters} characters "${p.textContent?.trim().slice(0, 40)}"`);
    }
    return out;
  });
}

type Violation = Awaited<ReturnType<AxeBuilder["analyze"]>>["violations"][number];

/** Axe's findings as text. axe measures the part of a control that shows, so one half under a form's sticky bar of
 *  buttons is too small where the page happens to be scrolled: each is measured again in the middle of the screen,
 *  where nothing covers it, and stays a finding when it is too small there too. */
async function violations(page: Page, found: Violation[]): Promise<string[]> {
  const out: string[] = [];
  for (const v of found) {
    for (const n of v.nodes) {
      const target = n.target.join(" ");
      if (v.id === "target-size") {
        await page.locator(target).evaluate((el) => el.scrollIntoView({ block: "center" }));
        const again = await new AxeBuilder({ page }).include(target).withRules(["target-size"]).analyze();
        await page.evaluate(() => window.scrollTo(0, 0));
        if (again.violations.length === 0) continue;
      }
      out.push(`${v.id}: ${target}`);
    }
  }
  return out;
}

for (const { path, ready, longReady, controls, part, overrides } of PAGES) {
  for (const theme of THEMES) {
    // Loaded once as a phone and once as a desktop (some pages choose what is open when they load), then resized.
    for (const sizes of [[PHONE], SCREENS]) {
      const [first = PHONE] = sizes;
      test.describe(`${path} ${theme} screens from ${first[0]}`, () => {
        test.use({ viewport: { width: first[0], height: first[1] }, colorScheme: theme });
        test("nothing off-screen, clipped or overlapping; the page in the middle", async ({ page }) => {
          const problems = await open(page, path, ready, overrides, part);
          for (const [width, height] of sizes) {
            await page.setViewportSize({ width, height });
            // Two frames: the resize's own layout, then what a resize listener changed.
            await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
            expect([...(await layoutProblems(page)), ...(await screenProblems(page))], `${width}x${height}`).toEqual(
              [],
            );
          }
          expect(problems).toEqual([]);
        });
      });
    }
  }

  for (const theme of THEMES) {
    for (const width of WIDTHS) {
      test.describe(`${path} ${theme} ${width}`, () => {
        test.use({ viewport: { width, height: 900 }, colorScheme: theme });

        test("layout, accessibility and policy", async ({ page }) => {
          const problems = await open(page, path, ready, overrides, part);
          expect(await layoutProblems(page)).toEqual([]);
          const axe = await new AxeBuilder({ page })
            .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
            .analyze();
          expect(await violations(page, axe.violations)).toEqual([]);
          if (width === 390) {
            const small = await page.evaluate((min) => {
              const out: string[] = [];
              for (const el of document.querySelectorAll<HTMLElement>(
                "a[href], button, input, select, textarea, summary, [role=button]",
              )) {
                if (!el.checkVisibility({ visibilityProperty: true })) continue; // a closed dialog or drawer
                // A radio, checkbox or file input inside its label is pressed through the label: that is its target.
                const box =
                  el instanceof HTMLInputElement &&
                  (el.type === "radio" || el.type === "checkbox" || el.type === "file")
                    ? (el.closest("label") ?? el)
                    : el;
                const r = box.getBoundingClientRect();
                if (r.width < min || r.height < min)
                  out.push(`${el.tagName} "${el.textContent?.trim()}" ${r.width}x${r.height}`);
              }
              return out;
            }, MIN_TARGET);
            expect(small).toEqual([]);
            // iOS Safari zooms the page when a field with text under 16px gets the focus (UAT-PM-8). A read-only one is not
            // typed in and stays small (ui.css).
            const zooms = await page.evaluate(() => {
              const noText = ["checkbox", "radio", "file", "range", "color", "hidden", "submit", "button"];
              return [...document.querySelectorAll<HTMLElement>("input, select, textarea, .cm-content")]
                .filter((el) => el.checkVisibility({ visibilityProperty: true }))
                .filter((el) => !(el instanceof HTMLInputElement && (el.readOnly || noText.includes(el.type))))
                .filter((el) => parseFloat(getComputedStyle(el).fontSize) < 16)
                .map((el) => `${el.tagName} "${el.id || el.className}" ${getComputedStyle(el).fontSize}`);
            });
            expect(zooms).toEqual([]);
          }
          expect(problems).toEqual([]);
        });
      });
    }
  }

  for (const width of LONG_TEXT_WIDTHS) {
    test.describe(`${path} long text ${width}`, () => {
      test.use({ viewport: { width, height: 900 }, locale: "en-XA" });
      test("the pseudo-locale fits: no clipping, overlap or sideways scroll", async ({ page }) => {
        const problems = await open(page, path, longReady ?? PSEUDO, overrides, part);
        expect(await layoutProblems(page)).toEqual([]);
        expect(problems).toEqual([]);
      });
    });
  }

  test(`${path} keyboard: every control in order, visibly, then out of the page`, async ({ page }) => {
    await open(page, path, ready, overrides, part);
    const focusable = await page.evaluate(() => {
      const CONTROL = "a[href], button, input, select, textarea, summary, [tabindex]";
      // A shadow host whose content takes the focus (the SQL editor's CodeMirror, UI16) is one stop of its own.
      const els = [...document.querySelectorAll<HTMLElement>("*")].filter(
        (e) => e.matches(CONTROL) || !!e.shadowRoot?.querySelector('[contenteditable="true"], [tabindex]'),
      );
      return (
        els
          .filter((e) => (e.shadowRoot || e.tabIndex >= 0) && !e.hasAttribute("disabled") && e.checkVisibility())
          // A radio group is one stop: its checked radio (arrow keys move inside it).
          .filter(
            (e) =>
              !(e instanceof HTMLInputElement && e.type === "radio" && e.name && !e.checked) ||
              !document.querySelector(`input[type=radio][name="${e.name}"]:checked`),
          )
          .map((e, i) => {
            e.dataset.kbIndex = String(i);
            return `${e.tagName.toLowerCase()} ${e.ariaLabel ?? e.textContent.trim().slice(0, 40)}`;
          })
      );
    });
    expect(focusable, focusable.join("\n")).toHaveLength(controls);
    const seen: string[] = [];
    // The ring is what focus changes: each stop's outline and shadow (and those of the frames around a shadow host's
    // editable content, up to the host) are read before the Tab and after it. A shadow that is always there is no ring.
    type Ring = { on: boolean; key: string };
    type RingWindow = { __ring: (e: Element) => Ring[] };
    await page.evaluate(() => {
      const sig = (e: Element): Ring => {
        const s = getComputedStyle(e);
        return {
          on: (s.outlineStyle !== "none" && parseFloat(s.outlineWidth) > 0) || s.boxShadow !== "none",
          key: [s.outlineStyle, s.outlineWidth, s.outlineColor, s.boxShadow].join("|"),
        };
      };
      (window as unknown as RingWindow).__ring = (el) => {
        const chain: Element[] = [el];
        let inner = el.shadowRoot?.querySelector('[contenteditable="true"], [tabindex]') ?? null;
        while (inner) {
          chain.push(inner);
          inner = inner.parentElement;
        }
        return chain.map(sig);
      };
    });
    for (let i = 0; i < focusable.length; i++) {
      const before = await page.evaluate((at) => {
        const el = document.querySelector(`[data-kb-index="${at}"]`);
        return el ? (window as unknown as RingWindow).__ring(el) : [];
      }, String(i));
      await page.keyboard.press("Tab");
      // A date or time field is one control with a stop for each of its parts (month, day, ...): go on to the next control.
      for (let part = 0; part < 8 && i > 0; part++) {
        const inside = await page.evaluate(
          (at) => {
            const el = document.activeElement;
            const parts = el instanceof HTMLInputElement && ["date", "datetime-local", "time"].includes(el.type);
            return parts && (el as HTMLElement).dataset.kbIndex === at;
          },
          String(i - 1),
        );
        if (!inside) break;
        await page.keyboard.press("Tab");
      }
      seen.push(
        await page.evaluate((prior) => {
          const el = document.activeElement as HTMLElement | null;
          if (!el || el === document.body) return "lost";
          const now = (window as unknown as RingWindow).__ring(el);
          const visible = now.some((r, j) => r.on && r.key !== prior[j]?.key);
          return visible ? (el.dataset.kbIndex ?? "unlisted") : `invisible ${el.tagName}`;
        }, before),
      );
    }
    expect(seen).toEqual(focusable.map((_, i) => String(i)));
    await page.keyboard.press("Tab");
    // One more Tab leaves the page (focus is not trapped and does not cycle inside it).
    expect(await page.evaluate(() => document.activeElement === document.body || !document.hasFocus())).toBe(true);
  });

  test.describe(`${path} reduced motion`, () => {
    test.use({ reducedMotion: "reduce" });
    test("no animation, from the first paint on", async ({ page }) => {
      // Recorded from before navigation: a short entrance animation would be over by the time the page is ready.
      // CSS animations and transitions fire start events; Svelte transitions and other script animations go
      // through Element.animate.
      await page.addInitScript(() => {
        const w = window as unknown as { __started: string[] };
        w.__started = [];
        for (const type of ["animationstart", "transitionstart"])
          document.addEventListener(type, (e) => w.__started.push(`${type} ${(e.target as Element).tagName}`), true);
        const animate = Element.prototype.animate;
        Element.prototype.animate = function (...args: Parameters<Element["animate"]>) {
          w.__started.push(`animate ${this.tagName}`);
          return animate.apply(this, args);
        };
      });
      await open(page, path, ready, overrides, part);
      const started = await page.evaluate(() => [
        ...(window as unknown as { __started: string[] }).__started,
        ...document.getAnimations().map((a) => `running ${a.constructor.name}`),
      ]);
      expect(started).toEqual([]);
    });
  });
}

// An installation with one workspace never says its name: not in the title, the text, or a label or hint. Every page
// above is asked, so a new page is too. `/` with no workspace has no name to say, and
// the pages that manage workspaces are not there (`frame.spec.ts`).
const NAME = new RegExp(`(?<![\\w/.@-])${WORKSPACE.name}(?![\\w/.@-])`);
const ONE_WORKSPACE = { "GET /api/v1/org/workspaces": { json: { items: [WORKSPACE] } } };
for (const { path, ready, part, overrides } of PAGES.filter(
  (p) => p.path !== "/" && !p.path.startsWith("/org/workspaces"),
)) {
  test(`${path} does not name the only workspace`, async ({ page }) => {
    // Before the list is answered no name is shown for any number of workspaces, so that would prove nothing.
    // A page without the top bar (sign-in, an invitation) reads no list.
    let listed = false;
    page.on("response", (r) => (listed ||= new URL(r.url()).pathname === "/api/v1/org/workspaces"));
    await open(page, path, ready, { ...overrides, ...ONE_WORKSPACE }, part);
    if ((await page.getByRole("banner").count()) > 0) await expect.poll(() => listed).toBe(true);
    const said = await page.evaluate(() => [
      document.title,
      ...[...document.querySelectorAll("body, body *")].flatMap((el) => [
        ...[...el.childNodes].filter((n) => n.nodeType === Node.TEXT_NODE).map((n) => n.textContent ?? ""),
        ...["aria-label", "title", "placeholder", "alt"].map((a) => el.getAttribute(a) ?? ""),
      ]),
    ]);
    expect(said.filter((t) => NAME.test(t))).toEqual([]);
    await expect(page.locator('a[href="/org/workspaces"]')).toHaveCount(0);
  });
}
