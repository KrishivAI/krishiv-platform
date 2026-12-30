// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A pipeline's runs: the list, starting one, and the page of one run with Stop and Run again.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { COMPUTES, NOW, stubApi, type Overrides } from "./stubs";
import { CHOSEN, FAILED, GRAPH, ORDERS, PIPELINES, RUNNING, VERSIONS } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

const PAGE = "/w/acme/pipelines/pl_orders";
const ONE = `${PIPELINES}/pl_orders`;

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

const refusal = (status: number, errorClass: string, message: string) => ({
  status,
  json: { error: { code: "refused", class: errorClass, message, details: {}, support_id: "stub-1" } },
});

const run = (page: Page) => page.getByRole("button", { name: "Run", exact: true });

test.describe("the runs of a pipeline", () => {
  test("lists them, and each opens its page", async ({ page }) => {
    await open(page, `${PAGE}?tab=runs`);
    const table = page.getByRole("region", { name: "Runs of this pipeline" });
    const failed = table.getByRole("row").nth(1);
    await expect(failed).toContainText("Failed");
    await expect(failed).toContainText("Priya Shah");
    await expect(failed).toContainText("All");
    await expect(failed.getByRole("link")).toHaveAttribute("href", `${PAGE}/runs/run_3`);
    await expect(table.getByRole("row").nth(2)).toContainText("main.sales.orders_by_day");
    await expect(page.locator(".k-facts > div", { hasText: "Last run" })).toContainText("Failed");
  });

  test("Run starts one and opens it", async ({ page }) => {
    const stubs = await open(page, PAGE, { [`POST ${ONE}:run`]: { status: 202, json: RUNNING } });
    await run(page).click();
    await expect(page).toHaveURL(new RegExp(`${PAGE}/runs/run_4$`));
    const sent = stubs.sent.find((s) => s.method === "POST" && s.request.url().endsWith(":run"));
    expect(sent?.request.postDataJSON()).toEqual({});
    expect(sent?.request.headers()["idempotency-key"]).toBeTruthy();
  });

  test("a refused run says why, and stays on the page", async ({ page }) => {
    await open(page, PAGE, {
      [`POST ${ONE}:run`]: refusal(409, "KRISHIV_PIPELINE_RUN_UNAVAILABLE", "This engine cannot run a pipeline."),
    });
    await run(page).click();
    await expect(page.getByText("The run could not be started")).toBeVisible();
    await expect(run(page)).toBeEnabled();
  });

  test("a version that runs but is not among the newest is still named, with Run and Edit", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}/versions`]: { json: { items: [VERSIONS[0]], next_page_token: "older" } },
    });
    await expect(page.locator(".k-facts > div", { hasText: "Deployed version" })).toContainText(String(GRAPH.version));
    await expect(run(page)).toBeEnabled();
    await expect(page.getByRole("link", { name: "Edit", exact: true })).toHaveCount(0);
    await page
      .getByRole("button", { name: /^More actions/ })
      .first()
      .click();
    await expect(page.getByRole("menuitem", { name: "Edit", exact: true })).toHaveAttribute("href", `${PAGE}/edit`);
  });

  test("one that was never deployed has no Run, and says what comes first", async ({ page }) => {
    await open(page, PAGE, {
      [`GET ${ONE}`]: { json: { ...ORDERS, state: undefined } },
      [`GET ${ONE}/versions`]: { json: { items: [] } },
      [`GET ${ONE}/updates`]: { json: { items: [] } },
    });
    await expect(page.getByText("Deploy a version first.")).toBeVisible();
    await expect(run(page)).toHaveCount(0);
    await expect(page.getByRole("link", { name: "Edit", exact: true })).toHaveAttribute("href", `${PAGE}/edit`);
  });
});

test.describe("a run", () => {
  test("under way: its datasets, and Stop", async ({ page }) => {
    const stubs = await open(page, `${PAGE}/runs/run_4`, {
      [`POST ${ONE}:stop`]: { json: { stopping: "run_4" } },
      [`GET ${ONE}/updates/run_4`]: [{ json: RUNNING }, { json: { ...RUNNING, cancel_requested: true } }],
    });
    const rows = page.getByRole("region", { name: "Datasets of this run" }).getByRole("row");
    await expect(rows.nth(1)).toContainText("main.sales.orders_new");
    await expect(rows.nth(1)).toContainText("Running");
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(page.getByRole("status").getByText(/^Stop is asked for/)).toBeVisible();
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.path.endsWith(":stop"))).toHaveLength(1);
  });

  test("one that has not started is cancelled at once", async ({ page }) => {
    const waiting = { ...RUNNING, state: "queued", started_at: undefined, refreshes: undefined } as const;
    await open(page, `${PAGE}/runs/run_4`, {
      [`POST ${ONE}:stop`]: { json: { cancelled: "run_4" } },
      [`GET ${ONE}/updates/run_4`]: [{ json: waiting }, { json: { ...waiting, state: "cancelled", ended_at: NOW } }],
    });
    await expect(page.getByText("The datasets are listed once the run starts.")).toBeVisible();
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(page.getByText("The run was cancelled before it started.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Run again" })).toBeVisible();
  });

  test("one the engine has not confirmed says what it waits for, at every size", async ({ page }) => {
    const waiting = {
      ...RUNNING,
      state: "waiting",
      wait_reason: "start_unconfirmed",
      started_at: undefined,
      refreshes: undefined,
    } as const;
    await open(page, `${PAGE}/runs/run_4`, { [`GET ${ONE}/updates/run_4`]: { json: waiting } });
    await expect(
      page.getByRole("status").getByText("Waits to learn whether the engine started the run."),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("a continuous run says since when, how often it was started again and what it waits for", async ({ page }) => {
    const lasting = {
      ...RUNNING,
      continuous: true,
      restarts_last_hour: 2,
      compute_id: "cmp_01jde6x3rgf8xsrbaebxn7q37b",
      state: "waiting",
      wait_reason: "compute_unreachable",
    } as const;
    await open(page, `${PAGE}/runs/run_4`, {
      [`GET ${ONE}/updates/run_4`]: { json: lasting },
      ["GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes"]: {
        json: { items: COMPUTES.items.map((c) => (c.id === "cmp-2" ? { ...c, id: lasting.compute_id } : c)) },
      },
    });
    await expect(page.getByRole("main").getByText("Running since")).toBeVisible();
    await expect(page.getByRole("main").getByText("Restarts in the last hour")).toBeVisible();
    await expect(page.getByRole("status").getByText(/^The old compute does not answer\./)).toBeVisible();
    await expect(page.getByRole("link", { name: "Stop compute" })).toHaveAttribute("href", "/w/acme/computes/default");
    await fitsEverywhere(page, page.getByRole("main"));
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
  });

  for (const [reason, text] of [
    ["engine_not_ready", "Waits for the engine to be ready. It is asked again soon."],
    [
      "start_refused",
      "The engine refused to start the run 10 times in a row. Check the compute, then cancel this run and start another.",
    ],
    [
      "start_unanswered",
      "The engine did not answer 5 starts of this run. Check the compute, then cancel this run and start another.",
    ],
  ] as const) {
    test(`one that waits with ${reason} says why, at every size`, async ({ page }) => {
      const waiting = {
        ...RUNNING,
        state: "waiting",
        wait_reason: reason,
        started_at: undefined,
        refreshes: undefined,
      } as const;
      await open(page, `${PAGE}/runs/run_4`, { [`GET ${ONE}/updates/run_4`]: { json: waiting } });
      await expect(page.getByRole("status").getByText(text)).toBeVisible();
      await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
      await fitsEverywhere(page, page.getByRole("main"));
    });
  }

  test("one that ended before Stop reached it says so", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_4`, {
      [`POST ${ONE}:stop`]: { json: {} },
      [`GET ${ONE}/updates/run_4`]: [{ json: RUNNING }, { json: { ...RUNNING, state: "completed", ended_at: NOW } }],
    });
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(page.getByText("The run had already ended.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toHaveCount(0);
  });

  test("a refused stop says why, and Stop stays", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_4`, {
      [`POST ${ONE}:stop`]: refusal(403, "KRISHIV_PERMISSION_DENIED", "You need WRITE on this pipeline."),
    });
    await page.getByRole("button", { name: "Stop", exact: true }).click();
    await expect(page.getByText("The run could not be stopped")).toBeVisible();
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeEnabled();
  });

  test("changes in place while it is under way, and says when the connection is lost", async ({ page }) => {
    await page.clock.install({ time: new Date(NOW) });
    const stubs = await stubApi(page, {
      [`GET ${ONE}/updates/run_4`]: [
        { json: RUNNING },
        { json: { ...RUNNING, refreshes: RUNNING.refreshes?.map((d) => ({ ...d, state: "completed" })) } },
        refusal(503, "KRISHIV_UNAVAILABLE", "Not now."),
      ],
    });
    await page.goto(`${PAGE}/runs/run_4`);
    await stubs.settled();
    const table = page.getByRole("region", { name: "Datasets of this run" });
    await expect(table.getByText("Completed")).toHaveCount(1);
    await page.clock.runFor(10_500);
    await expect(table.getByText("Completed")).toHaveCount(3);
    await expect(async () => {
      await page.clock.runFor(10_000);
      await expect(page.getByText(/^The connection is lost/)).toBeVisible({ timeout: 200 });
    }).toPass();
    await expect(table.getByText("Completed")).toHaveCount(3);
  });

  test("failed: which dataset, why, and what it held up", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_3`);
    const failure = page.getByRole("region", { name: "main.sales.orders_new failed" });
    await expect(failure).toContainText("Division by zero");
    await expect(failure).toContainText("DIVIDE_BY_ZERO");
    await expect(failure).toContainText("Datasets skipped because of it: 1");
  });

  test("a message the reader may not see is named as hidden", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_3`, {
      [`GET ${ONE}/updates/run_3`]: { json: { ...FAILED, error_message: undefined, error_message_withheld: true } },
    });
    await expect(page.getByText(/^The message is hidden/)).toBeVisible();
  });

  test("Run again asks for the same datasets", async ({ page }) => {
    const stubs = await open(page, `${PAGE}/runs/run_2`, { [`POST ${ONE}:run`]: { status: 202, json: RUNNING } });
    await page.getByRole("button", { name: "Run again" }).click();
    await expect(page).toHaveURL(/runs\/run_4$/);
    expect(
      stubs.sent.find((s) => s.method === "POST" && s.request.url().endsWith(":run"))?.request.postDataJSON(),
    ).toEqual({
      datasets: CHOSEN.datasets,
      include_downstream: true,
    });
  });

  test("of a deleted pipeline cannot run again", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_2`, { [`GET ${ONE}`]: { json: { ...ORDERS, deleted_at: NOW } } });
    await expect(page.getByRole("heading", { level: 1, name: /^Run of/ })).toBeVisible();
    await expect(page.getByRole("button", { name: "Run again" })).toHaveCount(0);
  });

  test("that is not there says so", async ({ page }) => {
    await open(page, `${PAGE}/runs/run_9`, {
      [`GET ${ONE}/updates/run_9`]: refusal(404, "KRISHIV_NOT_FOUND", "Not found."),
    });
    await expect(page.getByText("No such run")).toBeVisible();
  });

  for (const [what, id] of [
    ["under way", "run_4"],
    ["failed", "run_3"],
    ["its graph", "run_3?tab=graph"],
    ["its events", "run_3?tab=events"],
    ["a dataset of it", "run_3?dataset=main.sales.orders_new"],
  ] as const) {
    test(`${what}: fits every size and has no axe violation`, async ({ page }) => {
      await open(page, `${PAGE}/runs/${id}`);
      await expect(page.getByRole("heading", { level: 1, name: /^Run of/ })).toBeVisible();
      expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
      // The panel of a dataset lies over the page below 1600 px, so it is measured by itself.
      await fitsEverywhere(page, page.getByRole(id.includes("dataset=") ? "dialog" : "main"));
    });
  }
});
