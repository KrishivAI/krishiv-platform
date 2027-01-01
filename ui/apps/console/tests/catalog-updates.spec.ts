// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Updates tab of a materialized view: how it stands, updating it, and how and why each update was done.
import { expect, test, type Page } from "@playwright/test";
import { axe, LOOKUP, open, ORDER_PAGE, refusal } from "./catalog-page";
import {
  DATASET_PAGE,
  DATASET_PATH,
  RUN_API,
  STATE,
  STATE_API,
  UPDATES,
  UPDATES_API,
  USAGE_API,
} from "./stubs-datasets";
import { RUNNING } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

const part = (page: Page) => page.getByRole("region", { name: "Updates", exact: true });
const standing = (page: Page) => part(page).locator("p[role=status]");
const rows = (page: Page) => part(page).getByRole("list", { name: "Last updates" }).getByRole("listitem");
const button = (page: Page) => part(page).getByRole("button", { name: "Update now" });
const stateIs = (over: Partial<typeof STATE>) => ({ ...DATASET_PAGE, [STATE_API]: { json: { ...STATE, ...over } } });

test.describe("the updates of a materialized view", () => {
  test("show its state, and how and why each was done", async ({ page }) => {
    await open(page, DATASET_PATH, DATASET_PAGE);
    await expect(standing(page)).toHaveText("Up to date");
    await expect(part(page).getByRole("link", { name: "orders_daily" })).toHaveAttribute(
      "href",
      "/w/acme/pipelines/pl_orders",
    );
    await expect(part(page).locator("dl")).toContainText("1,234");
    await expect(rows(page)).toHaveCount(4);
    await expect(rows(page).nth(0)).toContainText("Only what changed · 12 s");
    await expect(rows(page).nth(1)).toContainText("Failed · 4 s · DIVIDE_BY_ZERO");
    await expect(rows(page).nth(2)).toContainText("Computed in full · 48 s · The source keeps no change feed.");
    await expect(rows(page).nth(3)).toContainText("First fill · 30 s");
    await expect(rows(page).nth(2).getByRole("link")).toHaveAttribute("href", "/w/acme/pipelines/pl_orders/runs/plu_2");
    await axe(page);
  });

  test("fit every screen, light and dark", async ({ page }) => {
    await open(page, DATASET_PATH, stateIs({ state: "failed", refreshing: true }));
    await expect(rows(page)).toHaveCount(4);
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("Update now asks for this one only, and reads the state again", async ({ page }) => {
    const answers = { ...stateIs({ state: "stale" }), [RUN_API]: { json: RUNNING } };
    const stubs = await open(page, DATASET_PATH, answers);
    await expect(standing(page)).toHaveText("Behind its sources");
    const again = page.waitForRequest((r) => r.url().endsWith("orders_by_day/state"));
    await button(page).click();
    await again;
    const sent = stubs.sent.find((s) => s.method === "POST" && s.path.endsWith(":run"));
    expect(sent?.request.postDataJSON()).toEqual({ datasets: ["main.sales.orders_by_day"] });
    expect(sent?.request.headers()["idempotency-key"]).toBeTruthy();
    await expect(page).toHaveURL(/orders_by_day\?tab=updates$/);
  });

  test("a refused update says so and keeps the page", async ({ page }) => {
    await open(page, DATASET_PATH, { ...DATASET_PAGE, [RUN_API]: refusal(403, "forbidden") });
    await button(page).click();
    await expect(part(page).getByText("The update could not be started")).toBeVisible();
    await expect(rows(page)).toHaveCount(4);
  });

  test("a failed one that is being updated says both, and offers no second update", async ({ page }) => {
    await open(page, DATASET_PATH, stateIs({ state: "failed", refreshing: true }));
    await expect(standing(page)).toHaveText(/The last update failed\s*Updating now/);
    await expect(button(page)).toBeDisabled();
  });

  for (const [state, text] of [
    ["paused", "Its pipeline is paused."],
    ["blocked_by_policy", "A policy on it or on its sources keeps it from being updated."],
  ] as const) {
    test(`${state} says why, and has no button`, async ({ page }) => {
      await open(page, DATASET_PATH, stateIs({ state }));
      await expect(standing(page)).toContainText(text);
      await expect(button(page)).toHaveCount(0);
    });
  }

  test("a state this console does not know is shown as it is", async ({ page }) => {
    await open(page, DATASET_PATH, stateIs({ state: "resting" }));
    await expect(standing(page)).toHaveText("resting");
  });

  test("without the pipeline's rights there is no button and no link to a run", async ({ page }) => {
    await open(page, DATASET_PATH, {
      ...DATASET_PAGE,
      [STATE_API]: { json: { ...STATE, pipeline: undefined } },
      [USAGE_API]: refusal(404, "not_found"),
    });
    await expect(rows(page)).toHaveCount(4);
    await expect(button(page)).toHaveCount(0);
    await expect(rows(page).getByRole("link")).toHaveCount(0);
    await expect(part(page).getByText("Queries in 30 days")).toHaveCount(0);
  });

  test("a person who may not read it sees its state only", async ({ page }) => {
    await open(page, DATASET_PATH, { ...DATASET_PAGE, [UPDATES_API]: refusal(404, "not_found") });
    await expect(standing(page)).toHaveText("Up to date");
    await expect(part(page).getByText("You need READ on it to see its updates")).toBeVisible();
  });

  test("one that no pipeline fills says so", async ({ page }) => {
    await open(page, DATASET_PATH, { ...DATASET_PAGE, [STATE_API]: refusal(404, "not_found") });
    await expect(part(page)).toHaveText("No pipeline updates this dataset");
  });

  test("a state that cannot be read is an error, not the last answer", async ({ page }) => {
    await open(page, DATASET_PATH, { ...DATASET_PAGE, [STATE_API]: refusal(500, "internal") });
    await expect(part(page).getByRole("button", { name: "Try again" })).toBeVisible();
    await expect(standing(page)).toHaveCount(0);
  });

  test("older updates are read when asked for", async ({ page }) => {
    await open(page, DATASET_PATH, {
      ...DATASET_PAGE,
      [UPDATES_API]: { json: { items: UPDATES.slice(0, 2), next_page_token: "next" } },
    });
    await expect(rows(page)).toHaveCount(2);
    await expect(part(page).getByRole("button", { name: "Show older updates" })).toBeVisible();
  });
});

test("a table has no Updates tab", async ({ page }) => {
  await open(page, ORDER_PAGE, LOOKUP);
  await expect(page.getByRole("link", { name: "History", exact: true })).toBeVisible();
  await expect(page.getByRole("link", { name: "Updates", exact: true })).toHaveCount(0);
});
