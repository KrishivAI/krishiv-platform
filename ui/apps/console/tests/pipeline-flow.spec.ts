// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A deployed pipeline: its graph, the panel of a dataset, its schedule, Pause and Resume, and a run's events.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { NOW, stubApi, type Overrides } from "./stubs";
import { ACCESS, EVENTS, GRAPH, ORDERS, PIPELINES, TRIGGERS } from "./stubs-pipelines";

const PAGE = "/w/acme/pipelines/pl_orders";
const ONE = `${PIPELINES}/pl_orders`;
const EXPLAIN = "POST /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/access:explain";

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const refusal = (status: number, errorClass: string, message: string, details: unknown = {}) => ({
  status,
  json: { error: { code: "refused", class: errorClass, message, details, support_id: "stub-1" } },
});

const graph = (page: Page) => page.getByRole("region", { name: "Datasets of this pipeline and what they read" });
const panel = (page: Page) => page.getByRole("dialog", { name: "main.sales.orders_by_day" });
const menu = (page: Page) =>
  page
    .getByRole("main")
    .getByRole("button", { name: /^More actions/ })
    .first();

test.describe("the graph of a pipeline", () => {
  for (const [what, width, height] of [
    ["beside the content", 1920, 1080],
    ["a drawer", 1024, 768],
    ["the full width of a phone", 390, 844],
  ] as const) {
    test(`a dataset opens its panel: ${what}`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await open(page, PAGE);
      await expect(page.getByRole("link", { name: "Graph", exact: true })).toHaveAttribute("aria-current", "page");
      const node = page.getByRole("main").getByRole("button", { name: /orders_by_day/ });
      await node.click();
      await expect(page).toHaveURL(/dataset=main\.sales\.orders_by_day/);
      await expect(panel(page)).toBeVisible();
      await expect(panel(page).getByRole("link", { name: "Open in the catalog" })).toHaveAttribute(
        "href",
        "/w/acme/catalog/main/sales/orders_by_day",
      );
      expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
      const box = await panel(page).boundingBox();
      if (width === 390) expect(box?.width).toBe(390);
      if (width === 1024) expect(box?.width).toBe(480);
      await panel(page).getByRole("button", { name: "Close", exact: true }).click();
      await expect(panel(page)).toBeHidden();
      await expect(page).not.toHaveURL(/dataset=/);
      await expect(node).toBeFocused();
    });
  }

  test("the panel leads to what a dataset reads, and Back returns", async ({ page }) => {
    await open(page, `${PAGE}?dataset=main.sales.orders_by_day`);
    await panel(page).getByRole("link", { name: "main.sales.orders_raw" }).click();
    const raw = page.getByRole("dialog", { name: "main.sales.orders_raw" });
    await expect(raw).toBeVisible();
    await expect(raw.getByRole("link", { name: "main.sales.orders", exact: true })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/orders",
    );
    const history = raw.getByRole("region", { name: "Runs that refreshed this dataset" });
    await expect(history.getByRole("row")).toHaveCount(3);
    await expect(history).toContainText("Full refresh: The query changed.");
    await expect(history.getByRole("link", { name: "run_3" })).toHaveAttribute("href", `${PAGE}/runs/run_3`);
    await page.goBack();
    await expect(panel(page)).toBeVisible();
  });

  test("a dataset the deployed version does not have says so", async ({ page }) => {
    await open(page, `${PAGE}?dataset=main.sales.gone`);
    await expect(page.getByText("The deployed version has no dataset with this name.")).toBeVisible();
  });

  test("says when it has no dataset, and when some are left out", async ({ page }) => {
    await open(page, PAGE, { [`GET ${ONE}/graph`]: { json: { ...GRAPH, datasets: [] } } });
    await expect(page.getByRole("heading", { name: "No datasets" })).toBeVisible();
    await open(page, PAGE, { [`GET ${ONE}/graph`]: { json: { ...GRAPH, hidden: true } } });
    await expect(page.getByText(/^Some datasets or tables are left out/)).toBeVisible();
  });
});

test.describe("Pause and Resume", () => {
  test("Pause is in the menu, and a paused pipeline offers Resume in place of Run", async ({ page }) => {
    const paused = { ...ORDERS, state: "paused" };
    const stubs = await open(page, PAGE, {
      [`GET ${ONE}`]: [{ json: ORDERS }, { json: paused }],
      [`POST ${ONE}:pause`]: { json: paused },
    });
    await menu(page).click();
    await page.getByRole("menuitem", { name: "Pause" }).click();
    await expect(page.getByRole("button", { name: "Resume" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Run", exact: true })).toHaveCount(0);
    await expect(page.getByText("This pipeline is paused. Nothing starts a run until it is resumed.")).toBeVisible();
    const sent = stubs.sent.find((s) => s.method === "POST" && s.request.url().endsWith(":pause"));
    expect(sent?.request.headers()["idempotency-key"]).toBeTruthy();
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("a refused Resume says why", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}`]: { json: { ...ORDERS, state: "awaiting_owner" } },
      [`POST ${ONE}:resume`]: refusal(409, "KRISHIV_PIPELINE_AWAITING_OWNER", "Only the owner resumes it."),
    });
    await expect(page.getByText(/^This pipeline has a new owner\./)).toBeVisible();
    await page.getByRole("button", { name: "Resume" }).click();
    await expect(page.getByText("The pipeline could not be resumed")).toBeVisible();
  });
});

test.describe("the schedule of a pipeline", () => {
  const SCHEDULE = `${PAGE}?tab=schedule`;
  const form = (page: Page) => page.getByRole("form", { name: "Schedule" });

  test("saves a new target lag beside the schedule it had", async ({ page }) => {
    const cron = TRIGGERS.triggers.slice(0, 1);
    const after = { triggers: [...cron, { trigger: { kind: "target_lag", seconds: 1800 } }] };
    const stubs = await open(page, SCHEDULE, {
      [`GET ${ONE}/triggers`]: [{ json: { triggers: cron } }, { json: after }],
      [`PUT ${ONE}/triggers`]: { json: after },
    });
    const save = form(page).getByRole("button", { name: "Save", exact: true });
    await expect(save).toBeDisabled();
    await form(page).getByRole("button", { name: "Add target lag" }).click();
    await form(page).getByRole("textbox", { name: "Target lag" }).fill("0");
    await save.click();
    await expect(form(page).getByText("Give a whole number, from 1 minute to 31 days.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.method === "PUT")).toHaveLength(0);
    await form(page).getByRole("textbox", { name: "Target lag" }).fill("30");
    await form(page).getByRole("combobox", { name: "Unit" }).selectOption({ label: "Minutes" });
    await expect(form(page).getByText("Loading")).toHaveCount(0);
    await form(page).evaluate((el) => el.querySelector("fieldset")?.setAttribute("data-same", ""));
    await save.click();
    await expect(form(page).getByRole("status")).toHaveText("Saved.");
    // Saving draws no field again: what had the focus keeps it.
    await expect(form(page).locator("fieldset[data-same]")).toHaveCount(1);
    const sent = stubs.sent.find((s) => s.method === "PUT");
    expect(sent?.request.postDataJSON()).toEqual({
      triggers: [cron[0]?.trigger, { kind: "target_lag", seconds: 1800 }],
    });
  });

  test("a refused schedule is marked at its field, and the text stays", async ({ page }) => {
    await open(page, SCHEDULE, {
      [`PUT ${ONE}/triggers`]: refusal(400, "KRISHIV_INVALID_ARGUMENT", "Not a schedule.", [
        { field: "triggers[1]", problem: "Too short for this pipeline." },
      ]),
    });
    const lag = form(page).getByRole("textbox", { name: "Target lag" });
    await expect(form(page).getByText("The last runs took too long for this target lag.")).toBeVisible();
    await lag.fill("1");
    await form(page).getByRole("button", { name: "Save", exact: true }).click();
    await expect(form(page).getByText("Too short for this pipeline.")).toBeVisible();
    await expect(lag).toHaveValue("1");
  });

  test("a project's pipeline shows its schedule to read", async ({ page }) => {
    await open(page, "/w/acme/pipelines/pl_devices?tab=schedule");
    await expect(page.getByText("A project manages this pipeline. Change its schedule in the project.")).toBeVisible();
    await expect(page.getByText("At most 2 hours behind")).toBeVisible();
    await expect(form(page)).toHaveCount(0);
  });
});

test.describe("the permissions of a pipeline", () => {
  test("are a tab for those who may change them", async ({ page }) => {
    await open(page, `${PAGE}?tab=permissions`, {
      [EXPLAIN]: { json: { allowed: true, chain: [] } },
      "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/grants": { json: ACCESS },
    });
    await expect(page.getByRole("combobox", { name: /data-eng/ })).toBeVisible();
    await expect(page.getByRole("link", { name: "Permissions", exact: true })).toHaveAttribute("aria-current", "page");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  test("are not there for others", async ({ page }) => {
    await open(page, PAGE, { [EXPLAIN]: { json: { allowed: false, chain: [] } } });
    await expect(
      page.getByRole("navigation", { name: "Views of the pipeline" }).getByRole("link", { name: "Settings" }),
    ).toBeVisible();
    await expect(page.getByRole("link", { name: "Permissions", exact: true })).toHaveCount(0);
  });
});

test.describe("the graph and the events of a run", () => {
  test("the events are those of this run, oldest list order kept", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_3?tab=events`);
    const events = page.getByRole("region", { name: "Events of this run" });
    await expect(events.getByRole("row")).toHaveCount(1 + EVENTS.filter((e) => e.run === "run_3").length);
    await expect(events).toContainText("Computed in full");
    await expect(events).toContainText("The query changed.");
    await expect(events).toContainText("DIVIDE_BY_ZERO");
  });

  test("a run whose events are gone says how long they are kept", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_3?tab=events`, { [`GET ${ONE}/events`]: { json: { items: [] } } });
    await expect(page.getByText("No events of this run. Events are kept for 30 days.")).toBeVisible();
  });

  test("the graph shows the state of each dataset, and its panel what this run did", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page, `${PAGE}/runs/run_3?tab=graph`);
    const node = graph(page).getByRole("button", { name: /orders_new.*Failed/ });
    await node.click();
    const box = page.getByRole("dialog", { name: "main.sales.orders_new" });
    await expect(box.getByRole("heading", { name: "This run" })).toBeVisible();
    await expect(box).toContainText("DIVIDE_BY_ZERO");
  });
});

test("another tab leaves the page where it was scrolled, and the focus on the tab", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 500 });
  await open(page, `${PAGE}?tab=versions`);
  const tab = page.getByRole("link", { name: "Runs", exact: true });
  await tab.scrollIntoViewIfNeeded();
  await page.evaluate(() => window.scrollBy(0, 60));
  const before = await page.evaluate(() => window.scrollY);
  expect(before).toBeGreaterThan(0);
  await tab.focus();
  await page.keyboard.press("Enter");
  await expect(tab).toHaveAttribute("aria-current", "page");
  await expect(tab).toBeFocused();
  expect(await page.evaluate(() => window.scrollY)).toBeGreaterThan(0);
});
