// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A pipeline that reads a database's changes has a replication slot there: a deploy, a pause and a deletion say what
// that means for the database and wait for a confirmation.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import type { components } from "../src/lib/api/schema.gen";
import { NOW, stubApi, type Overrides } from "./stubs";
import { ORDERS, PIPELINES, PLAN, version } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

type PlannedSlot = components["schemas"]["PlannedSlot"];

const PAGE = "/w/acme/pipelines/pl_orders";
const ONE = `${PIPELINES}/pl_orders`;
const NAME = "krishiv_01jde6x3rgf8xsrbaebxn7q37a";

const CREATE: PlannedSlot = {
  action: "create",
  connection_id: "con_shop",
  slot_name: NAME,
  publication: "krishiv_pub",
  publication_mode: "provided",
  server: "db.shop:5432",
  database: "shop",
  tables: ["a", "b", "c", "d", "e", "f"].map((t) => `public.${t}`),
  wal_limit_bytes: 50 * 2 ** 30,
};
const DROP: PlannedSlot = {
  ...CREATE,
  action: "drop",
  connection_id: "con_old",
  server: "db.old:5432",
  database: "old_shop",
  publication_mode: "managed",
  tables: [],
  wal_limit_bytes: null,
};
const STAKE = {
  status: 409,
  json: {
    error: {
      code: "conflict",
      class: "KRISHIV_CDC_CONFIRMATION_REQUIRED",
      message: "The source keeps its log for this pipeline.",
      details: {
        slots: [
          {
            slot_name: NAME,
            retained_wal_bytes: 3 * 2 ** 30,
            safe_wal_size: 2 ** 30,
            wal_rate: 1_000_000,
            loss_expected_at: "2026-11-28T18:00:00Z",
          },
        ],
      },
      support_id: "stub-1",
    },
  },
};

async function open(page: Page, path: string, overrides: Overrides) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const more = async (page: Page, item: string) => {
  await page.getByRole("button", { name: /^More actions.*orders_daily/ }).click();
  await page.getByRole("menuitem", { name: item }).click();
};

test("a deploy waits until each slot is confirmed, and sends what was confirmed", async ({ page }) => {
  const added = PLAN.datasets.filter((d) => d.change !== "definition_changed");
  const stubs = await open(page, `${PAGE}/edit`, {
    [`POST ${ONE}:validate`]: { json: { ...PLAN, datasets: added, slots: [CREATE, DROP] } },
    [`POST ${ONE}:deploy`]: { json: version(3, "live") },
  });
  await page.getByRole("button", { name: "Deploy", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Deploy orders_daily" });
  const go = dialog.getByRole("button", { name: "Deploy", exact: true });
  const slots = dialog.getByRole("list", { name: "On the source database" });
  await expect(slots).toContainText(`Makes the replication slot ${NAME}`);
  await expect(slots).toContainText("In the database old_shop on db.old:5432.");
  await expect(slots).toContainText("public.e and 1 more table.");
  await expect(slots).toContainText("keeps at most 50 GiB of its log");
  await expect(slots).toContainText("Krishiv drops its publication krishiv_pub too.");
  await expect(slots.getByRole("checkbox", { checked: true })).toHaveCount(0);
  await expect(dialog.getByText("Slots still to confirm: 2")).toBeVisible();
  await fitsEverywhere(page, dialog);
  expect((await new AxeBuilder({ page }).include("dialog[open]").analyze()).violations).toEqual([]);

  await slots.getByRole("checkbox", { name: "Make this slot" }).check();
  await expect(go).toBeDisabled();
  await slots.getByRole("checkbox", { name: "Drop this slot" }).check();
  await go.click();
  await expect(dialog.getByText("Version 3 is live.")).toBeVisible();
  const sent = stubs.sent.find((s) => s.path.endsWith(":deploy"));
  expect(sent?.request.postDataJSON()).toEqual({
    fingerprint: "fp-1",
    slot_confirmations: [
      {
        action: "create",
        connection_id: "con_shop",
        slot_name: NAME,
        publication: "krishiv_pub",
        server: "db.shop:5432",
        database: "shop",
      },
      {
        action: "drop",
        connection_id: "con_old",
        slot_name: NAME,
        publication: "krishiv_pub",
        server: "db.old:5432",
        database: "old_shop",
      },
    ],
  });
});

test("slots that changed since the check are checked and confirmed anew", async ({ page }) => {
  await open(page, `${PAGE}/edit`, {
    [`POST ${ONE}:validate`]: [
      { json: { ...PLAN, datasets: [], slots: [CREATE] } },
      { json: { ...PLAN, datasets: [], slots: [CREATE, DROP], fingerprint: "fp-2" } },
    ],
    [`POST ${ONE}:deploy`]: STAKE,
  });
  await page.getByRole("button", { name: "Deploy", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Deploy orders_daily" });
  await expect(dialog.getByText("Nothing changes against the deployed version.")).toHaveCount(0);
  await dialog.getByRole("checkbox", { name: "Make this slot" }).check();
  await dialog.getByRole("button", { name: "Deploy", exact: true }).click();
  await dialog.getByRole("button", { name: "Check again" }).click();
  await expect(dialog.getByText("Slots still to confirm: 2")).toBeVisible();
  await expect(dialog.getByRole("checkbox", { checked: true })).toHaveCount(0);
});

test("a pause says what the database keeps, and needs the slot's name", async ({ page }) => {
  const stubs = await open(page, PAGE, {
    // Read once by the page and again after each answer.
    [`GET ${ONE}`]: [{ json: ORDERS }, { json: ORDERS }, { json: { ...ORDERS, state: "paused" } }],
    [`POST ${ONE}:pause`]: [STAKE, { json: { ...ORDERS, state: "paused" } }],
  });
  await more(page, "Pause");
  const dialog = page.getByRole("dialog", { name: "Pause “orders_daily”?" });
  await expect(dialog).toContainText(`keeps its log for the replication slot ${NAME}`);
  await expect(dialog).toContainText("It holds back 3 GiB now.");
  await expect(dialog).toContainText("At the present pace, changes are lost from");
  await expect(page.getByText("The pipeline could not be paused")).toHaveCount(0);
  await fitsEverywhere(page, dialog);
  expect((await new AxeBuilder({ page }).include("dialog[open]").analyze()).violations).toEqual([]);

  const go = dialog.getByRole("button", { name: "Pause" });
  await expect(go).toBeDisabled();
  await dialog.getByRole("textbox", { name: `Type ${NAME} to confirm` }).fill(NAME);
  await go.click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("This pipeline is paused.")).toBeVisible();
  const sent = stubs.sent.filter((s) => s.path.endsWith(":pause")).map((s) => s.request);
  expect(sent.map((r) => r.postDataJSON() as unknown)).toEqual([null, { confirm_slot: NAME }]);
  const keys = sent.map((r) => r.headers()["idempotency-key"]);
  expect(new Set(keys).size).toBe(2);
});

test("a pause that is refused after the confirmation says so in the dialog", async ({ page }) => {
  await open(page, PAGE, {
    [`POST ${ONE}:pause`]: [
      STAKE,
      {
        status: 503,
        json: { error: { code: "unavailable", message: "Try again.", details: {}, support_id: "stub-2" } },
      },
    ],
  });
  await more(page, "Pause");
  const dialog = page.getByRole("dialog", { name: "Pause “orders_daily”?" });
  await dialog.getByRole("textbox").fill(NAME);
  await dialog.getByRole("button", { name: "Pause" }).click();
  await expect(dialog.getByText("The pipeline could not be paused")).toBeVisible();
});

test("a deletion that drops a slot needs its name, and starts over when it is opened again", async ({ page }) => {
  const stubs = await open(page, PAGE, { [`DELETE ${ONE}`]: [STAKE, STAKE, { status: 204 }] });
  const dialog = page.getByRole("dialog", { name: "Delete “orders_daily”?" });
  const go = dialog.getByRole("button", { name: "Delete" });
  await more(page, "Delete");
  await expect(dialog.getByRole("textbox")).toHaveCount(0);
  await go.click();
  await expect(dialog).toContainText(`drops the replication slot ${NAME}`);
  await expect(go).toBeDisabled();
  await dialog.getByRole("button", { name: "Cancel" }).click();

  await more(page, "Delete");
  await expect(dialog.getByRole("textbox")).toHaveCount(0);
  await go.click();
  await dialog.getByRole("textbox", { name: `Type ${NAME} to confirm` }).fill(NAME);
  await go.click();
  await expect(dialog).toHaveCount(0);
  const sent = stubs.sent.filter((s) => s.method === "DELETE").map((s) => new URL(s.request.url()).search);
  expect(sent).toEqual(["", "", `?confirm_slot=${NAME}`]);
});
