// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the specs of the catalog pages share: the page opened on the stubs, its parts by role, and answers.
import { COMMITTER } from "./table-history";
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { NOW, OBJECT_ORDER, stubApi, type Overrides } from "./stubs";

export async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const DAY = 86_400_000;

export const at = (offsetDays: number) => new Date(Date.parse(NOW) + offsetDays * DAY).toISOString();

export const DROPPED = {
  retention_days: 7,
  items: [
    {
      id: "sch_sales",
      kind: "schema",
      name: "main.sales",
      dropped_at: at(-1),
      dropped_by: "usr_asha",
      dropped_by_name: "Asha Rao",
      purge_after: at(6),
      parent_id: "cat_main",
      parent_dropped: false,
      within: null,
      children: 1,
      grants: 3,
      name_taken: false,
      purge_rows: 2,
      purge_bytes: 2048,
    },
    {
      id: "tbl_orders",
      kind: "table",
      name: "main.sales.orders",
      dropped_at: at(-1),
      dropped_by: "usr_asha",
      dropped_by_name: "Asha Rao",
      purge_after: at(6),
      parent_id: "sch_sales",
      parent_dropped: true,
      within: "sch_sales",
      children: 0,
      grants: 1,
      name_taken: false,
      purge_rows: 1,
      purge_bytes: 2048,
    },
    {
      id: "tbl_tmp",
      kind: "table",
      name: "main.scratch.tmp",
      dropped_at: at(-3),
      dropped_by: null,
      dropped_by_name: null,
      purge_after: at(4),
      parent_id: "sch_scratch",
      parent_dropped: false,
      within: null,
      children: 0,
      grants: 0,
      name_taken: true,
      purge_rows: 1,
      purge_bytes: 512,
    },
  ],
};

export const refusal = (status: number, code: string, errorClass?: string) => ({
  status,
  json: {
    error: { code, ...(errorClass ? { class: errorClass } : {}), message: code, support_id: `stub-${status}` },
  },
});

export const row = (page: Page, name: string) =>
  page.getByRole("list", { name: "Recently deleted" }).getByRole("listitem").filter({ hasText: name }).first();

/** U6's axe rules on the page as it is shown. */

export async function axe(page: Page) {
  const found = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22a", "wcag22aa"])
    .analyze();
  expect(found.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`)).toEqual([]);
}

/** The links that show an object's parts, one of them, the part shown, and the facts under the name. */

export const tabs = (page: Page) => page.getByRole("navigation", { name: "Object pages" }).getByRole("link");

export const tab = (page: Page, name: string) =>
  page.getByRole("navigation", { name: "Object pages" }).getByRole("link", { name });

/** One action of the "…" menu in the head of an object's page. */
export async function fromMenu(page: Page, item: string, object = "main.sales.order") {
  await page.getByRole("button", { name: `More actions: ${object}` }).click();
  await page.getByRole("menuitem", { name: item, exact: true }).click();
}

export const shownPart = (page: Page) => page.locator(".o-panel");
/** One action from the "…" menu of a file's or folder's row. */

export const facts = (page: Page) => page.locator(".k-facts");
/** The value of one fact under the page's title. */

export const factOf = (page: Page, label: string) =>
  facts(page)
    .first()
    .locator("div")
    .filter({ has: page.locator("dt", { hasText: label }) })
    .locator("dd");

export const ORDER_PAGE = "/w/acme/catalog/main/sales/order";

export const LOOKUP = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
    json: { items: [{ id: "tbl_order", kind: "table", full_name: "main.sales.order" }] },
  },
};

/** Who made a commit, as the server stores it: the lists of people have the same id in its public form. */
export { COMMITTER };

export const COMMITS = {
  items: [
    {
      id: 12,
      snapshot_id: "9223372036854775001",
      committed_at: at(-1),
      committed_by: COMMITTER,
      operation: "overwrite",
      restore_statement: "RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854775001",
    },
    {
      id: 11,
      snapshot_id: "9223372036854774900",
      committed_at: at(-2),
      committed_by: null,
      committed_by_work: "catalog.branch_cleanup",
      operation: null,
      restore_statement: "RESTORE TABLE main.sales.order TO VERSION AS OF 9223372036854774900",
    },
  ],
};

export const lookupOf = (id: string, kind: string, full_name: string) => ({
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": { json: { items: [{ id, kind, full_name }] } },
});

// A volume's Files tab on the files API's draft shapes.
export const VOLUME_PAGE = "/w/acme/catalog/main/raw/landing";

export const VOL = "vol_landing";

export const FILES_API = `/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/volumes/${VOL}/files`;

export const uuid = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;

export const entry = (path: string, size: number) => ({
  path,
  file_id: `fil_${path.length}`,
  size,
  version: uuid(100 + path.length),
  modified_at: "2026-12-11T09:00:00Z",
  modified_by: { kind: "user", id: "usr_ana", name: "Ana" },
});

// One level a listing (`delimiter=/`) answers, by prefix.
const LEVELS: Record<string, { files: ReturnType<typeof entry>[]; folders?: string[] }> = {
  "": { files: [entry("readme.txt", 5)], folders: ["incoming/"] },
  "incoming/": { files: [entry("incoming/a.csv", 2048)], folders: ["incoming/2026/"] },
};

// The object store's public address (playwright.config.ts puts its origin in `connect-src`).
export const STORE = "http://store.test:9000";

export const ABC_SHA = "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";

export const VOLUME = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/lookup": {
    json: { items: [{ id: VOL, kind: "volume", full_name: "main.raw.landing" }] },
  },
  [`GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/objects/${VOL}`]: {
    json: {
      ...OBJECT_ORDER,
      id: VOL,
      kind: "volume",
      name: "landing",
      full_name: "main.raw.landing",
      comment: null,
      details: { managed: true },
      columns: [],
    },
  },
  [`GET ${FILES_API}`]: { json: LEVELS[""] },
  [`POST ${FILES_API}:upload`]: {
    status: 201,
    json: {
      handle: "fwh_1",
      file_id: "fil_2",
      expires_at: "2026-12-13T08:00:00Z",
      parts: [
        {
          number: 1,
          url: `${STORE}/lake/vol_landing/incoming/abc.txt?partNumber=1&X-Amz-Signature=abc`,
          headers: [
            ["content-length", "3"],
            ["x-amz-checksum-sha256", ABC_SHA],
          ],
        },
      ],
    },
  },
  [`POST ${FILES_API}:complete`]: { json: entry("incoming/abc.txt", 3) },
  [`POST ${FILES_API}:abort`]: { status: 204 },
};

export async function openVolume(page: Page, overrides: Overrides = VOLUME) {
  const url = test.info().project.use.baseURL ?? "http://127.0.0.1:4173";
  await page.context().addCookies([{ name: "krishiv_session", value: "s1", url }]);
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  const listed: URLSearchParams[] = [];
  // After stubApi, so this route answers the listing first.
  await page.route(
    (u) => u.pathname === FILES_API,
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      listed.push(query);
      return route.fulfill({ json: LEVELS[query.get("prefix") ?? ""] ?? { files: [] } });
    },
  );
  await page.goto(VOLUME_PAGE);
  await stubs.settled();
  return Object.assign(stubs, { listed });
}

export const sentTo = (stubs: Awaited<ReturnType<typeof open>>, path: string) =>
  stubs.sent.filter((s) => s.method === "POST" && s.path === path).map((s) => s.request);
