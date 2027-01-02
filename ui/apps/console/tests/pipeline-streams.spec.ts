// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The tables a pipeline reads live: how each stands, which one holds the source's log, copying one again and no longer
// reading it.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { LIVE_CHANGES_SERVED } from "../src/lib/catalog/served";
import { NOW, stubApi, type Overrides } from "./stubs";
import { MANAGED, ORDERS, PIPELINES } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

type Stream = components["schemas"]["IngestStream"];

const LATER = "no server answers it yet: LIVE_CHANGES_SERVED in src/lib/catalog/served.ts";
const PAGE = "/w/acme/pipelines/pl_orders";
const ONE = `${PIPELINES}/pl_orders`;
const API = PIPELINES.replace("/pipelines", "");
const STREAMS = `${API}/ingest/streams`;

const LIVE: Stream = {
  id: "ist_customers",
  pipeline_id: "pl_orders",
  connection_id: "con_shop",
  source_object: "public.customers",
  target_table: "main.sales.customers",
  target_table_id: "tbl_customers",
  mode: "snapshot_then_changes",
  state: "streaming",
  position: "0/3A1F7C8",
  last_commit_at: "2026-11-28T16:40:00Z",
  lag_seconds: 4,
  lag_bytes: 2048,
  rows_copied: 48_210,
  rows_total: 48_000,
  updated_at: "2026-11-28T16:40:00Z",
};
const STUCK: Stream = {
  ...LIVE,
  id: "ist_orders",
  source_object: "public.orders",
  target_table: "main.sales.orders",
  state: "failed",
  position: "0/2000060",
  lag_seconds: 7_300,
  lag_bytes: 3 * 2 ** 30,
  last_error: { class: "KRISHIV_INGEST_MERGE_FAILED", sqlstate: "23505", constraint: "orders_pkey" },
};
const COPYING: Stream = {
  ...LIVE,
  id: "ist_items",
  source_object: "public.order_items",
  target_table: "main.sales.order_items",
  state: "snapshotting",
  last_commit_at: null,
  lag_seconds: null,
  lag_bytes: null,
  rows_copied: 1_200_000,
  rows_total: 4_000_000,
};
const GONE: Stream = {
  ...LIVE,
  id: "ist_old",
  source_object: "public.carts",
  target_table: "main.sales.carts",
  state: "removed",
};
const WARNINGS = [
  "Change history is lost and starts again.",
  "Until the copy is done, readers can see an empty or part-filled table.",
];
const REQUEST: components["schemas"]["ResyncRequest"] = {
  id: "rsr_1",
  stream_id: STUCK.id,
  state: "estimated",
  estimate: { rows: 90_000, bytes: null, seconds: 660, keeps_history: false },
  slots: [],
  warnings: WARNINGS,
  created_at: NOW,
  expires_at: "2026-11-28T18:00:00Z",
};
const EVENTS = [
  { seq: 3, at: "2026-11-28T14:30:00Z", kind: "state", before: "streaming", after: "failed", update_id: "run_3" },
  { seq: 2, at: "2026-11-28T09:05:00Z", kind: "state", before: "pending", after: "resting" },
  { seq: 1, at: "2026-11-28T09:00:00Z", kind: "created", actor: ORDERS.owner },
];

const served = (streams: Stream[], more: Overrides = {}): Overrides => ({
  [`GET ${ONE}`]: { json: ORDERS },
  [`GET ${STREAMS}?pipeline_id=pl_orders&page_size=100`]: { json: { items: streams } },
  [`GET ${STREAMS}?pipeline_id=pl_orders&page_size=100&state=failed`]: {
    json: { items: streams.filter((s) => s.state === "failed") },
  },
  [`GET ${STREAMS}?pipeline_id=pl_orders&page_size=100&state=removed`]: { json: { items: [GONE] } },
  ...Object.fromEntries(
    [...streams, GONE].flatMap((s) => [
      [`GET ${STREAMS}/${s.id}`, { json: s }],
      [`GET ${STREAMS}/${s.id}/events`, { json: { items: EVENTS } }],
    ]),
  ),
  ...more,
});

async function open(page: Page, path: string, overrides: Overrides) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

test("a pipeline says nothing of live changes while the server does not answer them", async ({ page }) => {
  test.skip(LIVE_CHANGES_SERVED, "they are served");
  await open(page, `${PAGE}?tab=streams`, { [`GET ${ONE}`]: { json: ORDERS } });
  await expect(page.getByRole("heading", { level: 1, name: "orders_daily" })).toBeVisible();
  await expect(page.getByRole("link", { name: "Live changes" })).toHaveCount(0);
});

test.describe("live changes", () => {
  test.skip(!LIVE_CHANGES_SERVED, LATER);

  test("a stopped table is named on the pipeline's first tab and opens from there", async ({ page }) => {
    await open(page, PAGE, served([LIVE, STUCK]));
    await expect(page.getByText("public.orders gets no more changes.")).toBeVisible();
    await page.getByRole("link", { name: "See why" }).click();
    await expect(page).toHaveURL(/tab=streams&stream=ist_orders$/);
    await expect(page.getByRole("heading", { level: 2, name: "public.orders" })).toBeVisible();
    await expect(page.getByText("KRISHIV_INGEST_MERGE_FAILED")).toBeVisible();
    await expect(page.getByText("SQLSTATE 23505, constraint orders_pkey")).toBeVisible();
    await expect(page.getByText("gets no more changes")).toHaveCount(0);
  });

  test("a failed question for the stopped tables hides none that is known, and is said otherwise", async ({ page }) => {
    const ALL = `GET ${STREAMS}?pipeline_id=pl_orders&page_size=100`;
    const error = { code: "unavailable", message: "Try again.", details: {}, support_id: "stub-3" };
    const refused = { [`${ALL}&state=failed`]: { status: 503, json: { error } } };
    const unchecked = page.getByRole("status").filter({ hasText: "could not check whether every table" });
    await open(page, PAGE, served([LIVE, STUCK], refused));
    await expect(page.getByText("public.orders gets no more changes.")).toBeVisible();
    await expect(unchecked).toHaveCount(0);

    await open(page, PAGE, served([LIVE], { ...refused, [ALL]: { json: { items: [LIVE], next_page_token: "t2" } } }));
    await expect(unchecked).toBeVisible();
    await fitsEverywhere(page, unchecked);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await unchecked.getByRole("link", { name: "Open live changes" }).click();
    await expect(page).toHaveURL(/tab=streams$/);
    await expect(unchecked).toHaveCount(0);
  });

  test("stopped tables that may not be all of them are not given as an exact number", async ({ page }) => {
    const ALL = `GET ${STREAMS}?pipeline_id=pl_orders&page_size=100`;
    const error = { code: "unavailable", message: "Try again.", details: {}, support_id: "stub-3" };
    const second = { ...STUCK, id: "str_second", source_object: "public.second" };
    const partial = {
      [ALL]: { json: { items: [LIVE], next_page_token: "t2" } },
      [`${ALL}&state=failed`]: { json: { items: [STUCK, second], next_page_token: "t2" } },
      [`${ALL}&state=failed&page_token=t2`]: { status: 503, json: { error } },
    };
    await open(page, PAGE, served([LIVE], partial));
    const banner = page.getByRole("status").filter({ hasText: "At least 2 tables get no more changes." });
    await expect(banner).toContainText("could not check whether every table");
    await fitsEverywhere(page, banner);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("a pipeline opened by its name asks for its tables by its id", async ({ page }) => {
    const byName = { [`GET ${PIPELINES}/orders_daily`]: { json: ORDERS } };
    const stubs = await open(page, "/w/acme/pipelines/orders_daily", served([LIVE, STUCK], byName));
    await page.getByRole("link", { name: "See why" }).click();
    await expect(page.getByRole("heading", { level: 2, name: "public.orders" })).toBeVisible();
    await page.getByRole("link", { name: "Live changes" }).click();
    await expect(page.getByRole("list", { name: "Tables read live" }).getByRole("listitem")).toHaveCount(2);
    const asked = stubs.sent.filter((s) => s.path === STREAMS).map((s) => new URL(s.request.url()).searchParams);
    expect(new Set(asked.map((q) => q.get("pipeline_id")))).toEqual(new Set(["pl_orders"]));
  });

  test("a pipeline that reads nothing live has no such tab", async ({ page }) => {
    await open(page, PAGE, served([]));
    await expect(page.getByRole("link", { name: "Versions" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Live changes" })).toHaveCount(0);
  });

  test("the list says how each table stands and which one holds the log", async ({ page }) => {
    await open(page, `${PAGE}?tab=streams`, served([LIVE, STUCK, COPYING]));
    const rows = page.getByRole("list", { name: "Tables read live" }).getByRole("listitem");
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0)).toContainText("4 seconds behind");
    await expect(rows.nth(0)).toContainText("Live");
    await expect(rows.nth(1)).toContainText("2 hours behind");
    await expect(rows.nth(1)).toContainText("Stopped");
    await expect(rows.nth(2)).toContainText("1,200,000 of about 4,000,000 rows copied");
    const held = page.getByRole("status").filter({ hasText: "public.orders holds up the source's log" });
    await expect(held).toContainText("3 GiB");
    await expect(held).toContainText("0/2000060");
    const past = page.getByRole("list", { name: "No longer read" });
    await expect(past).toContainText("public.carts");
    await expect(past).not.toContainText("behind");
    await fitsEverywhere(page, page.getByRole("list", { name: "Tables read live" }));
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("the tables no longer read say when they could not be read, and a page without rows leads on", async ({
    page,
  }) => {
    const REMOVED = `GET ${STREAMS}?pipeline_id=pl_orders&page_size=100&state=removed`;
    const error = { code: "unavailable", message: "Try again.", details: {}, support_id: "stub-3" };
    const refused = { status: 503, json: { error } };
    const more = {
      // The console asks three times before it says so.
      [REMOVED]: [refused, refused, refused, { json: { items: [], next_page_token: "r2" } }],
      [`${REMOVED}&page_token=r2`]: { json: { items: [GONE] } },
    };
    await open(page, `${PAGE}?tab=streams`, served([LIVE], more));
    await expect(page.getByRole("list", { name: "Tables read live" }).getByRole("listitem")).toHaveCount(1);
    await expect(page.getByRole("heading", { level: 2, name: "No longer read" })).toBeVisible();
    const again = page.getByRole("button", { name: "Try again" });
    await fitsEverywhere(page, again);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await again.click();
    await expect(again).toHaveCount(0);
    await page.getByRole("button", { name: "Load more" }).click();
    await expect(page.getByRole("list", { name: "No longer read" })).toContainText("public.carts");
  });

  test("a table's page shows its history, and words it does not know as they are", async ({ page }) => {
    await open(page, `${PAGE}?tab=streams&stream=${STUCK.id}`, served([STUCK]));
    const rows = page.getByRole("region", { name: "What happened" }).getByRole("row");
    await expect(rows).toHaveCount(4);
    await expect(rows.nth(1)).toContainText("Now: Stopped");
    await expect(rows.nth(1)).toContainText("Krishiv");
    await expect(rows.nth(2)).toContainText("Now: resting");
    await expect(rows.nth(3)).toContainText("You");
    await expect(rows.nth(1).getByRole("link")).toHaveAttribute("href", /\/pipelines\/pl_orders\/runs\/run_3$/);
    await fitsEverywhere(page, rows.nth(1));
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.getByRole("link", { name: "All live tables" }).click();
    await expect(page).toHaveURL(/\?tab=streams$/);
  });

  test("copying again wants a reason, then the name of the table that is emptied", async ({ page }) => {
    const stubs = await open(
      page,
      `${PAGE}?tab=streams&stream=${STUCK.id}`,
      served([STUCK], {
        [`GET ${STREAMS}/${STUCK.id}`]: [
          { json: STUCK },
          { json: { ...STUCK, state: "resync_pending", last_error: null, pending_resync_id: "rsr_1" } },
        ],
        [`POST ${STREAMS}/${STUCK.id}:resync`]: { status: 201, json: REQUEST },
        [`POST ${API}/resync-requests/rsr_1:confirm`]: { status: 202, json: { ...REQUEST, state: "confirmed" } },
      }),
    );
    await page.getByRole("button", { name: "Copy again…" }).click();
    const why = page.getByRole("dialog", { name: "Copy public.orders again" });
    await why.getByRole("button", { name: "Continue" }).click();
    await expect(why.getByText("Say why.")).toBeVisible();
    await expect(why.getByLabel("Reason", { exact: true })).toBeFocused();
    await why.getByLabel("Reason", { exact: true }).fill("  The key changed. ");
    await why.getByRole("button", { name: "Continue" }).click();

    const sure = page.getByRole("dialog", { name: "Empty main.sales.orders and copy it again?" });
    for (const text of [...WARNINGS, "About 90,000 rows. The last copy took 11 minutes."])
      await expect(sure.getByText(text)).toBeVisible();
    const go = sure.getByRole("button", { name: "Empty and copy again" });
    await expect(go).toBeDisabled();
    await sure.getByLabel("Type main.sales.orders to confirm").fill("main.sales.orders");
    await go.click();

    await expect(sure).toBeHidden();
    await expect(page.getByText("Waiting to copy again")).toBeVisible();
    await expect(page.getByRole("button", { name: "Copy again…" })).toHaveCount(0);
    const sent = stubs.sent
      .filter((c) => c.method === "POST" && /resync/.test(c.path))
      .map((c) => c.request.postDataJSON() as unknown);
    expect(sent).toEqual([{ reason: "The key changed." }, { table_name: "main.sales.orders" }]);
  });

  test("copying again names the slot and the publication it drops, also when the server warns of nothing", async ({
    page,
  }) => {
    const slot: components["schemas"]["PlannedSlot"] = {
      action: "drop",
      connection_id: "con_shop",
      database: "shop",
      publication: "krishiv_pl_orders",
      publication_mode: "managed",
      server: "db.shop:5432",
      slot_name: "krishiv_orders",
      tables: [],
    };
    const json = { ...REQUEST, warnings: [], slots: [slot] };
    await open(
      page,
      `${PAGE}?tab=streams&stream=${STUCK.id}`,
      served([STUCK], { [`POST ${STREAMS}/${STUCK.id}:resync`]: { status: 201, json } }),
    );
    await page.getByRole("button", { name: "Copy again…" }).click();
    const why = page.getByRole("dialog", { name: "Copy public.orders again" });
    await why.getByLabel("Reason", { exact: true }).fill("The key changed.");
    await why.getByRole("button", { name: "Continue" }).click();
    const sure = page.getByRole("dialog", { name: "Empty main.sales.orders and copy it again?" });
    await expect(sure.getByText("Drops the replication slot krishiv_orders")).toBeVisible();
    await expect(sure.getByText("In the database shop on db.shop:5432.")).toBeVisible();
    await expect(sure.getByText("Krishiv drops its publication krishiv_pl_orders too.")).toBeVisible();
    await expect(sure.getByRole("checkbox")).toHaveCount(0);
    await fitsEverywhere(page, sure);
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("a refused copy says why and leaves the table alone", async ({ page }) => {
    const message = "This table is being synced again already.";
    await open(
      page,
      `${PAGE}?tab=streams&stream=${STUCK.id}`,
      served([STUCK], {
        [`POST ${STREAMS}/${STUCK.id}:resync`]: {
          status: 409,
          json: { error: { code: "conflict", message, support_id: "stub-1" } },
        },
      }),
    );
    await page.getByRole("button", { name: "Copy again…" }).click();
    const why = page.getByRole("dialog");
    await why.getByLabel("Reason", { exact: true }).fill("x");
    await why.getByRole("button", { name: "Continue" }).click();
    await expect(why.getByText(message)).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(why).toBeHidden();
    await expect(page.getByRole("button", { name: "Copy again…" })).toBeFocused();
  });

  test("a table is no longer read once its name is typed", async ({ page }) => {
    const stubs = await open(
      page,
      `${PAGE}?tab=streams&stream=${LIVE.id}`,
      served([LIVE], {
        [`GET ${STREAMS}/${LIVE.id}`]: [{ json: LIVE }, { json: { ...LIVE, state: "removed" } }],
        [`POST ${STREAMS}/${LIVE.id}:detach`]: { status: 202, json: { ...LIVE, state: "removed" } },
      }),
    );
    await page.getByRole("button", { name: "Stop reading…" }).click();
    const sure = page.getByRole("dialog", { name: "Stop reading public.customers?" });
    await sure.getByLabel("Type public.customers to confirm").fill("public.customers");
    const go = sure.getByRole("button", { name: "Stop reading" });
    await go.click();
    await expect(sure.getByText("Say why.")).toBeVisible();
    await sure.getByLabel("Reason", { exact: true }).fill("Not needed.");
    await go.click();
    await expect(sure).toBeHidden();
    await expect(page.getByText("main.sales.customers stays as it was after the last change.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Stop reading…" })).toHaveCount(0);
    const sent = stubs.sent.filter((c) => c.path.endsWith(":detach")).map((c) => c.request.postDataJSON() as unknown);
    expect(sent).toEqual([{ source_object: "public.customers", reason: "Not needed." }]);
  });

  test("a project's pipeline and a table of another one offer nothing to change", async ({ page }) => {
    await open(
      page,
      `${PAGE}?tab=streams&stream=${LIVE.id}`,
      served([LIVE], { [`GET ${ONE}`]: { json: { ...MANAGED, id: "pl_orders" } } }),
    );
    await expect(page.getByRole("heading", { level: 2, name: "public.customers" })).toBeVisible();
    await expect(page.getByRole("button", { name: /Copy again|Stop reading/ })).toHaveCount(0);
    await page.goto("about:blank");
    await page.unrouteAll();
    const other = { ...LIVE, pipeline_id: "pl_devices" };
    await open(page, `${PAGE}?tab=streams&stream=${LIVE.id}`, served([other]));
    await expect(page.getByText("Table not found")).toBeVisible();
  });
});
