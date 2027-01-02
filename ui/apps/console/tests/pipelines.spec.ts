// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Pipelines: the list, a pipeline with its versions and settings, and the editor with its dry run and deploy.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES, NOW, stubApi, type Overrides } from "./stubs";
import { FAILED, FILES, GONE, ORDERS, PIPELINES, PLAN, RUNNING, VERSIONS, version } from "./stubs-pipelines";
import { fitsEverywhere } from "./widths";

const LIST = "/w/acme/pipelines";
const PAGE = `${LIST}/pl_orders`;
const EDIT = `${PAGE}/edit`;
const ONE = `${PIPELINES}/pl_orders`;

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}

/** An error body of the server. */
const refusal = (status: number, errorClass: string, message: string, details: unknown = {}) => ({
  status,
  json: { error: { code: "refused", class: errorClass, message, details, support_id: "stub-1" } },
});

const asAnswer = (status: number) => {
  const { json } = refusal(status, "KRISHIV_UNAVAILABLE", "Not now.");
  return { status, contentType: "application/json", body: JSON.stringify(json) };
};

const MAY_CREATE: Overrides = {
  "GET /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/me/capabilities": {
    json: { ...CAPABILITIES, verbs: { ...CAPABILITIES.verbs, pipeline: ["CREATE"] } },
  },
};

async function readAgain(page: Page, s: number) {
  await page.clock.setFixedTime(new Date(Date.parse(NOW) + s * 1000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
}

const files = (page: Page) => page.getByRole("region", { name: "Files", exact: true });
const editorText = (page: Page, path: string) => page.getByRole("textbox", { name: `Text of ${path}` });

async function type(page: Page, path: string, text: string) {
  await editorText(page, path).click();
  await page.keyboard.press("Control+End");
  await page.keyboard.type(text);
}

test.describe("the list", () => {
  test("shows the pipelines, and the address holds the filters", async ({ page }) => {
    const stubs = await open(page, LIST);
    const table = page.getByRole("table", { name: "List of pipelines" });
    await expect(table.getByRole("link", { name: "orders_daily" })).toHaveAttribute("href", PAGE);
    await expect(table.getByRole("link", { name: "device_events" })).toBeVisible();

    await page.getByRole("combobox", { name: "Owner" }).selectOption({ label: "You" });
    await expect(page).toHaveURL(/owner=me/);
    await expect(table.getByRole("link", { name: "device_events" })).toHaveCount(0);

    await page.getByRole("combobox", { name: "Show" }).selectOption({ label: "Deleted" });
    await expect(page).toHaveURL(/show=deleted/);
    await expect(table.getByText("orders_old")).toBeVisible();
    expect(stubs.sent.some((s) => s.request.url().includes("deleted=true"))).toBe(true);
  });

  test("a name search with no match can be cleared", async ({ page }) => {
    await open(page, LIST);
    await page.getByRole("searchbox", { name: "Search by name" }).fill("zzz");
    await expect(page.getByText("No match", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Clear filters" }).click();
    await expect(page.getByRole("link", { name: "orders_daily" })).toBeVisible();
    await expect(page).toHaveURL(new RegExp(`${LIST}$`));
  });

  test("offers a new pipeline only where the server can make one", async ({ page }) => {
    await open(page, LIST);
    await expect(page.getByRole("link", { name: "orders_daily" })).toBeVisible();
    await expect(page.getByRole("main").getByRole("button", { name: "New pipeline" })).toHaveCount(0);
  });

  test("makes a pipeline and opens its editor", async ({ page }) => {
    const stubs = await open(page, LIST, { ...MAY_CREATE, [`POST ${PIPELINES}`]: { status: 201, json: ORDERS } });
    await page.getByRole("main").getByRole("button", { name: "New pipeline" }).first().click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("textbox", { name: "Name" }).fill("orders_daily");
    await dialog.getByRole("button", { name: /^Create/ }).click();
    await expect(page).toHaveURL(new RegExp(`${EDIT}$`));
    const made = stubs.sent.find((s) => s.method === "POST" && s.path === PIPELINES);
    expect(made?.request.postDataJSON()).toEqual({ name: "orders_daily" });
  });

  test("restores a deleted pipeline, and says when it could not", async ({ page }) => {
    const stubs = await open(page, `${LIST}?show=deleted`, {
      [`POST ${PIPELINES}/pl_old:undelete`]: [
        refusal(409, "KRISHIV_PIPELINE_NAME_TAKEN", "The name is in use."),
        { json: { ...GONE, deleted_at: undefined } },
      ],
    });
    const restore = async () => {
      await page.getByRole("button", { name: /orders_old/ }).click();
      await page.getByRole("menuitem", { name: "Restore" }).click();
    };
    await restore();
    await expect(page.getByText("“orders_old” could not be restored.")).toBeVisible();
    await restore();
    await expect(page.getByText("“orders_old” could not be restored.")).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.path.endsWith(":undelete"))).toHaveLength(2);
  });

  test("the owner is You for one's own, a name for another's", async ({ page }) => {
    await open(page, LIST);
    await expect(page.getByRole("row", { name: /orders_daily/ })).toContainText("You");
    await expect(page.getByRole("row", { name: /device_events/ })).toContainText("Priya Shah");
  });

  test("an empty workspace says so", async ({ page }) => {
    await open(page, LIST, { [`GET ${PIPELINES}`]: { json: { items: [] } } });
    await expect(page.getByText("No pipelines yet.")).toBeVisible();
  });

  test("fits every size", async ({ page }) => {
    await open(page, LIST);
    await expect(page.getByRole("link", { name: "orders_daily" })).toBeVisible();
    await fitsEverywhere(page, page.getByRole("main"));
  });
});

test.describe("a pipeline", () => {
  const settings = (page: Page) => page.getByRole("complementary", { name: "Settings" });

  test("shows its tables, its updates and its settings, under Jobs in the menu", async ({ page }) => {
    await open(page, PAGE);
    const main = page.getByRole("main");
    await expect(page.getByRole("heading", { level: 1, name: "orders_daily" })).toBeVisible();
    await expect(main.getByRole("heading", { name: "Tables", exact: true })).toBeVisible();
    await expect(main.getByRole("list", { name: "Updates of this pipeline" }).getByRole("link")).not.toHaveCount(0);
    await expect(settings(page)).toContainText("Version 2");
    await expect(settings(page)).toContainText("Version 3 is saved and not live");
    await expect(settings(page)).toContainText("At most 2 hours behind", { ignoreCase: true });
    await expect(page.getByRole("link", { name: "Change", exact: true })).toHaveAttribute("href", EDIT);
    await expect(
      page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true }),
    ).toHaveAttribute("aria-current", /page|true/);
  });

  test("tells the next update in the schedule's time zone, and marks a failed one in the list beside", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1920, height: 1080 });
    await open(page, PAGE);
    await expect(page.getByRole("main")).toContainText("tomorrow at 06:00 Europe/Berlin");
    await expect(page.getByRole("link", { name: /^orders_daily\s?, its last update failed$/ })).toBeVisible();
  });

  test("on a phone its tables stand in the order the data flows", async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await open(page, PAGE);
    const rows = page.getByRole("list", { name: "Datasets of this pipeline and what they read" }).getByRole("listitem");
    await expect(rows).toHaveCount(4);
    const names = await rows.allInnerTexts();
    expect(names.map((text) => /orders(_raw|_new|_by_day)?/.exec(text)?.[0])).toEqual([
      "orders",
      "orders_raw",
      "orders_new",
      "orders_by_day",
    ]);
  });

  test("each of its settings views opens from beside it, and leads back", async ({ page }) => {
    await open(page, PAGE);
    for (const [name, search] of [
      ["When it updates", "schedule"],
      ["Versions", "versions"],
      ["Name, storage and delete", "settings"],
    ] as const) {
      await settings(page).getByRole("link", { name, exact: true }).click();
      await expect(page).toHaveURL(new RegExp(`tab=${search}$`));
      await expect(page.getByRole("heading", { level: 1, name, exact: true })).toBeVisible();
      await page.getByRole("main").getByRole("link", { name: "orders_daily" }).first().click();
      await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
    }
  });

  test("the versions say which one is live", async ({ page }) => {
    await open(page, `${PAGE}?tab=versions`);
    const main = page.getByRole("main");
    await expect(main.getByText("Deployed", { exact: true })).toBeVisible();
    await expect(main.getByText("Replaced", { exact: true })).toBeVisible();
  });

  test("a version shows its files, and what changed since the one before", async ({ page }) => {
    await open(page, `${PAGE}?version=3`);
    await expect(page.getByRole("heading", { name: "Version 3" })).toBeVisible();
    await page.getByRole("combobox", { name: "What to show" }).selectOption({ label: "Compare with version 2" });
    const diff = page.getByRole("region", { name: "Changes in sql/orders.sql" });
    await expect(diff).toContainText("count(*)");
    await expect(diff).toContainText("sum(amount)");
    await expect(page.getByRole("link", { name: "Edit from this version" })).toHaveAttribute("href", `${EDIT}?from=3`);
  });

  test("a version before it whose files are not served says so, and does not load for ever", async ({ page }) => {
    await open(page, `${PAGE}?version=3`, { [`GET ${ONE}/versions/2`]: { json: version(2, "live") } });
    await page.getByRole("combobox", { name: "What to show" }).selectOption({ label: "Compare with version 2" });
    await expect(page.getByText("You can read this pipeline but not its files.")).toBeVisible();
    await expect(page.locator(".k-loading")).toHaveCount(0);
  });

  test("a version that is not there says so", async ({ page }) => {
    await open(page, `${PAGE}?version=9`, {
      [`GET ${ONE}/versions/9`]: refusal(404, "KRISHIV_NOT_FOUND", "Not found."),
    });
    await expect(page.getByText("No such version")).toBeVisible();
  });

  test("opened by its name, all of it is read and asked for by its id, also once the name is another one's", async ({
    page,
  }) => {
    const NAMED = `${PIPELINES}/orders_daily`;
    const other = { ...ORDERS, id: "pl_other", description: "Another one.", current_version: 1 };
    const overrides: Overrides = {
      [`GET ${NAMED}`]: { json: ORDERS },
      [`POST ${ONE}:pause`]: { json: { ...ORDERS, state: "paused" } },
      [`GET ${PIPELINES}/pl_other`]: { json: other },
      [`GET ${PIPELINES}/pl_other/versions`]: {
        json: { items: [{ ...version(1, "saved"), message: "Of the other" }] },
      },
      [`GET ${PIPELINES}/pl_other/updates`]: { json: { items: [] } },
    };
    const parts: string[] = [];
    page.on("request", (r) => {
      const { pathname } = new URL(r.url());
      if (pathname.startsWith(`${NAMED}/`) || pathname.startsWith(`${NAMED}:`)) parts.push(pathname);
    });
    const stubs = await open(page, `${LIST}/orders_daily`, overrides);
    await expect(page.getByRole("list", { name: "Updates of this pipeline" })).toBeVisible();
    await page.getByRole("button", { name: /More/ }).click();
    await page.getByRole("menuitem", { name: "Delete" }).click();
    await expect(page.getByRole("dialog")).toBeVisible();

    overrides[`GET ${NAMED}`] = { json: other };
    await readAgain(page, 60);
    await expect(page.getByText("Another one.")).toBeVisible();
    // What was about to be deleted was the first one.
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("list", { name: "Updates of this pipeline" })).toHaveCount(0);
    expect(parts).toEqual([]);

    overrides[`GET ${NAMED}`] = { json: ORDERS };
    await readAgain(page, 120);
    await expect(page.getByText("Orders by day")).toBeVisible();
    await page.getByRole("button", { name: /More/ }).click();
    await page.getByRole("menuitem", { name: "Pause" }).click();
    await expect.poll(() => stubs.sent.map((s) => s.path)).toContain(`${ONE}:pause`);
    expect(parts).toEqual([]);
  });

  test("opened by its name, it is paused at once, also when it cannot be read again", async ({ page }) => {
    const NAMED = `${PIPELINES}/orders_daily`;
    const overrides: Overrides = {
      [`GET ${NAMED}`]: { json: ORDERS },
      [`POST ${ONE}:pause`]: { json: { ...ORDERS, state: "paused" } },
    };
    const stubs = await open(page, `${LIST}/orders_daily`, overrides);
    await page.getByRole("button", { name: /More/ }).click();
    overrides[`GET ${NAMED}`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    let refused = 0;
    page.on("response", (r) => {
      if (new URL(r.url()).pathname === NAMED && r.status() === 503) refused += 1;
    });
    await page.getByRole("menuitem", { name: "Pause" }).click();
    await expect.poll(() => stubs.sent.map((s) => s.path)).toContain(`${ONE}:pause`);
    // The read after it and its two more tries have failed.
    await expect.poll(() => refused, { timeout: 15_000 }).toBe(3);
    await page.evaluate(() => new Promise((r) => setTimeout(r, 200)));
    await expect(page.getByRole("button", { name: "Resume" })).toBeVisible();
  });

  test("a pipeline that is not there says so", async ({ page }) => {
    await open(page, `${LIST}/pl_none`, {
      [`GET ${PIPELINES}/pl_none`]: refusal(404, "KRISHIV_NOT_FOUND", "Not found."),
    });
    await expect(page.getByRole("heading", { level: 1, name: "No such pipeline" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Update now" })).toHaveCount(0);
  });

  for (const status of [403, 404])
    test(`a pipeline read before is not shown again after a ${status}, nor when a later read fails otherwise`, async ({
      page,
    }) => {
      const overrides: Overrides = {};
      const stubs = await open(page, LIST, overrides);
      await page.getByRole("table").getByRole("link", { name: "orders_daily" }).click();
      const head = page.getByRole("heading", { level: 1 });
      await expect(head).toHaveText("orders_daily");
      await stubs.settled();

      const no = refusal(status, "KRISHIV_REFUSED", "Refused.");
      const all = ["", "/updates", "/versions", "/graph", "/events", "/triggers", "/plan"];
      for (const rest of all) overrides[`GET ${ONE}${rest}`] = no;
      overrides[`GET ${PIPELINES}`] = no;
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      await expect(head).not.toHaveText("orders_daily");
      await expect(page.getByText("orders_daily")).toHaveCount(0);
      await expect(page.getByRole("button", { name: "Update now" })).toHaveCount(0);

      const down = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
      for (const rest of all) overrides[`GET ${ONE}${rest}`] = down;
      overrides[`GET ${PIPELINES}`] = down;
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 120_000));
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      await expect(page.getByRole("main").getByText("Not now.").first()).toBeVisible();
      await expect(page.getByText("orders_daily")).toHaveCount(0);
    });

  for (const tab of ["", "?tab=settings", "?tab=versions", "?tab=schedule"])
    test(`a read refused beside a pipeline that may still be read does not break the page: ${tab || "overview"}`, async ({
      page,
    }) => {
      const overrides: Overrides = {};
      const stubs = await open(page, `${PAGE}${tab}`, overrides);
      const head = page.getByRole("heading", { level: 1 });
      await expect(head).toBeVisible();
      await stubs.settled();
      const before = await head.textContent();
      for (const rest of ["/updates", "/triggers"])
        overrides[`GET ${ONE}${rest}`] = refusal(403, "KRISHIV_REFUSED", "Refused.");
      const again = page.waitForResponse((r) => r.status() === 403);
      await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      await again;
      await stubs.idle();
      await expect(head).toHaveText(before ?? "");
    });

  test("one that a project manages can only be read", async ({ page }) => {
    await open(page, `${LIST}/pl_devices`);
    await expect(page.getByText("Managed by a project")).toBeVisible();
    await expect(page.getByRole("link", { name: "See the files" })).toHaveAttribute("href", `${LIST}/pl_devices/edit`);
    await expect(page.getByRole("button", { name: "Update now" })).toBeVisible();
    await expect(page.getByRole("link", { name: "Change", exact: true })).toHaveCount(0);
    await expect(page.getByRole("main").getByRole("button", { name: /^More actions/ })).toHaveCount(0);
    await expect(page.getByText("prj_devices")).toBeVisible();
  });

  test("the settings rename it with the version they read", async ({ page }) => {
    const stubs = await open(page, `${PAGE}?tab=settings`, {
      [`PATCH ${ONE}`]: { json: { ...ORDERS, name: "orders", version: 8 } },
      [`GET ${ONE}`]: [{ json: ORDERS }, { json: { ...ORDERS, name: "orders", version: 8 } }],
    });
    const runsAs = page.locator(".k-facts > div", { has: page.locator("dt", { hasText: "Runs as" }) });
    await expect(runsAs.locator("dd")).toHaveText("You");
    await page.getByRole("textbox", { name: "Name" }).fill("orders");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Saved.", { exact: true })).toBeVisible();
    const sent = stubs.sent.find((s) => s.method === "PATCH");
    expect(sent?.request.postDataJSON()).toEqual({ name: "orders", description: ORDERS.description });
    expect(sent?.request.headers()["if-match"]).toBe('"7"');
  });

  test("the settings say how it runs, with continuous runs turned off", async ({ page }) => {
    await open(page, `${PAGE}?tab=settings`);
    const mode = page.getByRole("group", { name: "How it runs" });
    await expect(mode.getByRole("radio", { name: /^Triggered/ })).toBeChecked();
    await expect(mode.getByRole("radio", { name: /^Triggered/ })).toBeDisabled();
    await expect(mode.getByRole("radio", { name: /^Continuous/ })).toBeDisabled();
    await expect(mode).toContainText("Counts, deduplication and joins need a triggered run.");
    await expect(mode.getByText("Continuous runs are not available yet.")).toBeVisible();
    await fitsEverywhere(page, page.getByRole("main"));
  });

  test("a deleted pipeline offers Restore in place of Update now", async ({ page }) => {
    const stubs = await open(page, PAGE, {
      [`DELETE ${ONE}`]: { status: 204 },
      [`GET ${ONE}`]: [{ json: ORDERS }, { json: { ...ORDERS, deleted_at: NOW } }],
    });
    await page
      .getByRole("main")
      .getByRole("button", { name: /^More actions/ })
      .first()
      .click();
    await page.getByRole("menuitem", { name: "Delete" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText("Its tables and their data stay");
    await dialog.getByRole("button", { name: /^Delete/ }).click();
    await expect(dialog).toBeHidden();
    await expect(page.getByRole("button", { name: "Restore" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Update now" })).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.method === "DELETE")).toHaveLength(1);
  });

  test("says when its updates could not be read again, or older ones not at all", async ({ page }) => {
    await page.clock.install({ time: new Date(NOW) });
    const down = { status: 503, json: { error: { code: "unavailable", message: "Down.", support_id: "s-1" } } };
    const first = Array.from({ length: 6 }, (_, i) => ({ ...FAILED, id: `run_a${i}` }));
    const overrides: Overrides = {
      [`GET ${ONE}/updates`]: { json: { items: [{ ...RUNNING, id: "run_9" }, ...first], next_page_token: "p2" } },
    };
    await stubApi(page, overrides);
    await page.goto(PAGE);
    const main = page.getByRole("main");
    const more = main.getByRole("button", { name: "Show more" });
    await more.click();
    overrides[`GET ${ONE}/updates`] = down;
    await more.click();
    for (let i = 0; i < 5; i += 1) await page.clock.runFor(2_000);
    await expect(main.getByText(/could not be read/)).toBeVisible();
    await expect(main.getByRole("list", { name: "Updates of this pipeline" }).getByRole("link")).toHaveCount(7);
  });

  test("says that older updates could not be read until they are asked for again", async ({ page }) => {
    await page.clock.install({ time: new Date(NOW) });
    const first = [
      { ...RUNNING, id: "run_9" },
      ...Array.from({ length: 6 }, (_, i) => ({ ...FAILED, id: `run_a${i}` })),
    ];
    let reads = 0;
    let down = true;
    await stubApi(page, {
      [`GET ${ONE}/updates`]: {
        json: (q: URLSearchParams) => {
          if (q.has("page_token")) return { items: [{ ...FAILED, id: "run_b" }] };
          reads += 1;
          return { items: first, next_page_token: "p2" };
        },
      },
    });
    await page.route(/\/updates\?.*page_token=/, (route) => (down ? route.fulfill(asAnswer(503)) : route.fallback()));
    await page.goto(PAGE);
    const main = page.getByRole("main");
    const more = main.getByRole("button", { name: "Show more" });
    await more.click();
    await more.click();
    const said = main.getByText("Not now.");
    for (let i = 0; i < 5; i += 1) await page.clock.runFor(2_000);
    await expect(said).toBeVisible();
    const before = reads;
    for (let i = 0; i < 8; i += 1) await page.clock.runFor(2_000);
    await expect.poll(() => reads).toBeGreaterThan(before);
    await expect(said).toBeVisible();
    down = false;
    await main
      .getByRole("button", { name: /Show more|Try again/ })
      .first()
      .click();
    await expect(said).toHaveCount(0);
    await expect(main.getByRole("list", { name: "Updates of this pipeline" }).getByRole("link")).toHaveCount(8);
  });

  for (const [what, path] of [
    ["its page", PAGE],
    ["a dataset", `${PAGE}?dataset=main.sales.orders_by_day`],
    ["the schedule", `${PAGE}?tab=schedule`],
    ["the versions", `${PAGE}?tab=versions`],
    ["a version", `${PAGE}?version=3`],
    ["the settings", `${PAGE}?tab=settings`],
    ["a managed one", `${LIST}/pl_devices`],
  ] as const) {
    test(`${what}: fits every size`, async ({ page }) => {
      await open(page, path);
      await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
      // The panel of a dataset lies over the page below 1600 px, so it is measured by itself.
      await fitsEverywhere(page, page.getByRole(path.includes("dataset=") ? "dialog" : "main"));
    });
  }
});

test.describe("the editor", () => {
  test("saves the files as a new version", async ({ page }) => {
    const stubs = await open(page, EDIT, {
      [`PATCH ${ONE}`]: { json: { ...ORDERS, current_version: 4, version: 8 } },
    });
    await expect(page.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- checked");
    await expect(page.getByText("Unsaved changes")).toBeVisible();
    await page.keyboard.press("Control+s");
    await expect(page.getByText("Saved as version 4.")).toBeVisible();
    const sent = stubs.sent.find((s) => s.method === "PATCH")?.request.postDataJSON() as { files: typeof FILES };
    expect(sent.files.map((f) => f.path)).toEqual(FILES.map((f) => f.path));
    expect(sent.files[1]?.content).toBe(`${FILES[1]?.content ?? ""}-- checked`);
  });

  test("the keys of the frame are text in a file", async ({ page }) => {
    await open(page, EDIT);
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- n / n");
    await expect(editorText(page, "sql/orders.sql")).toContainText("-- n / n");
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  const THEIRS = FILES.map((f, i) => (i === 1 ? { ...f, content: `${f.content}-- theirs\n` } : f));

  test("a new version of the same files, as a deploy makes, is no conflict", async ({ page }) => {
    const newer = { ...ORDERS, current_version: 4, version: 8 };
    const stubs = await open(page, EDIT, {
      [`PATCH ${ONE}`]: [
        refusal(412, "KRISHIV_PRECONDITION_FAILED", "The pipeline changed."),
        { json: { ...newer, current_version: 5, version: 9 } },
      ],
      [`GET ${ONE}`]: [{ json: ORDERS }, { json: newer }],
      [`GET ${ONE}/versions/4`]: { json: { ...version(4, "live"), files: FILES } },
    });
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Saved as version 5.")).toBeVisible();
    await expect(page.getByRole("alert")).toHaveCount(0);
    const last = stubs.sent.filter((s) => s.method === "PATCH").at(-1);
    expect(last?.request.headers()["if-match"]).toBe('"8"');
  });

  test("a version someone else saved keeps the typed text", async ({ page }) => {
    const newer = { ...ORDERS, current_version: 4, version: 8 };
    const stubs = await open(page, EDIT, {
      [`PATCH ${ONE}`]: [
        refusal(412, "KRISHIV_PRECONDITION_FAILED", "The pipeline changed."),
        { json: { ...newer, current_version: 5, version: 9 } },
      ],
      [`GET ${ONE}`]: [{ json: ORDERS }, { json: newer }],
      [`GET ${ONE}/versions/4`]: { json: { ...version(4, "saved"), files: THEIRS } },
    });
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    const alert = page.getByRole("alert").filter({ hasText: "Someone saved version 4 while you were editing." });
    await expect(alert.getByRole("link", { name: "See version 4" })).toHaveAttribute("href", `${PAGE}?version=4`);
    await alert.getByRole("button", { name: "Keep my text" }).click();
    await expect(editorText(page, "sql/orders.sql")).toContainText("-- mine");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Saved as version 5.")).toBeVisible();
    const last = stubs.sent.filter((s) => s.method === "PATCH").at(-1);
    expect(last?.request.headers()["if-match"]).toBe('"8"');
  });

  /** The page reads again what it has, `s` seconds after the start. */
  for (const status of [403, 404])
    test(`the text goes when the pipeline may not be read any more: ${status}`, async ({ page }) => {
      const overrides: Overrides = {};
      const stubs = await open(page, EDIT, overrides);
      await files(page).getByText("orders.sql").click();
      await expect(editorText(page, "sql/orders.sql")).toBeVisible();
      await stubs.settled();
      for (const rest of ["", "/versions", "/versions/3"])
        overrides[`GET ${ONE}${rest}`] = refusal(status, "KRISHIV_REFUSED", "Refused.");
      await readAgain(page, 60);
      await expect(page.getByText(status === 404 ? "No such pipeline" : "Refused.").first()).toBeVisible();
      await expect(editorText(page, "sql/orders.sql")).toHaveCount(0);

      const down = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
      for (const rest of ["", "/versions", "/versions/3"]) overrides[`GET ${ONE}${rest}`] = down;
      await readAgain(page, 120);
      await stubs.idle();
      await expect(editorText(page, "sql/orders.sql")).toHaveCount(0);
    });

  test("typed text is hidden while it is not known whether the pipeline may be read, and then is back", async ({
    page,
  }) => {
    const overrides: Overrides = {};
    const stubs = await open(page, EDIT, overrides);
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await stubs.settled();
    overrides[`GET ${ONE}`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    overrides[`GET ${ONE}/versions/3`] = refusal(403, "KRISHIV_REFUSED", "Refused.");
    await readAgain(page, 60);
    const text = editorText(page, "sql/orders.sql");
    await expect(page.getByText("Not now.").first()).toBeVisible();
    await expect(text).toBeHidden();
    delete overrides[`GET ${ONE}`];
    delete overrides[`GET ${ONE}/versions/3`];
    await page.getByRole("button", { name: "Try again" }).click();
    await expect(text).toContainText("-- mine");
  });

  test("opened by its name, the text stays its own and is saved to it once the name is another one's", async ({
    page,
  }) => {
    const other = { ...ORDERS, id: "pl_other", current_version: 1 };
    const overrides: Overrides = {
      [`GET ${PIPELINES}/orders_daily`]: { json: ORDERS },
      [`GET ${PIPELINES}/pl_other`]: { json: other },
      // Its files may not be read, which takes its own text away, not this one's.
      [`GET ${PIPELINES}/pl_other/versions/1`]: { json: version(1, "saved") },
      [`PATCH ${ONE}`]: { json: { ...ORDERS, current_version: 4, version: 8 } },
    };
    const stubs = await open(page, `${LIST}/orders_daily/edit`, overrides);
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await stubs.settled();
    overrides[`GET ${PIPELINES}/orders_daily`] = { json: other };
    await readAgain(page, 60);
    await stubs.idle();
    await expect(editorText(page, "sql/orders.sql")).toContainText("-- mine");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect.poll(() => stubs.sent.filter((s) => s.method === "PATCH").map((s) => s.path)).toEqual([ONE]);

    // Gone itself, its text goes too, whatever has its name.
    for (const rest of ["", "/versions", "/versions/3", "/versions/4"])
      overrides[`GET ${ONE}${rest}`] = refusal(404, "KRISHIV_NOT_FOUND", "Not found.");
    await readAgain(page, 120);
    await expect(editorText(page, "sql/orders.sql")).toHaveCount(0);
  });

  test("opened again by a name that is another one's now, the text is the other one's", async ({ page }) => {
    const other = { ...ORDERS, id: "pl_other", name: "orders_new", current_version: 1 };
    const overrides: Overrides = {
      [`GET ${PIPELINES}/orders_daily`]: { json: ORDERS },
      [`GET ${PIPELINES}/pl_other`]: { json: other },
      [`GET ${PIPELINES}/pl_other/versions/1`]: {
        json: { ...version(1, "saved"), files: [{ path: "sql/other.sql", content: "SELECT 'the other'" }] },
      },
    };
    const stubs = await open(page, `${LIST}/orders_daily/edit`, overrides);
    await expect(files(page).getByText("orders.sql")).toBeVisible();
    await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true }).click();
    await expect(files(page)).toHaveCount(0);
    await stubs.settled();
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    let answer = () => {};
    const held = new Promise<void>((done) => (answer = done));
    await page.route(
      (url) => url.pathname === `${PIPELINES}/orders_daily`,
      async (route) => {
        await held;
        return route.fulfill({ json: other });
      },
    );
    await page.goBack();
    await expect(page).toHaveURL(/orders_daily\/edit$/);
    // Whose files they are is not known yet.
    await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
    await expect(files(page)).toHaveCount(0);
    answer();
    await expect(files(page).getByText("other.sql")).toBeVisible();
    await expect(page).toHaveTitle(/orders_new/);
  });

  test("opened again by a name that cannot be looked up, no text is opened until it is known whose it is", async ({
    page,
  }) => {
    const other = { ...ORDERS, id: "pl_other", name: "orders_daily", current_version: 1 };
    const overrides: Overrides = {
      [`GET ${PIPELINES}/orders_daily`]: { json: ORDERS },
      [`GET ${PIPELINES}/pl_other`]: { json: other },
      [`GET ${PIPELINES}/pl_other/versions/1`]: {
        json: { ...version(1, "saved"), files: [{ path: "sql/other.sql", content: "SELECT 'the other'" }] },
      },
    };
    const stubs = await open(page, `${LIST}/orders_daily/edit`, overrides);
    await expect(files(page).getByText("orders.sql")).toBeVisible();
    await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true }).click();
    await expect(files(page)).toHaveCount(0);
    await stubs.settled();
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    overrides[`GET ${PIPELINES}/orders_daily`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    await page.goBack();
    const again = page.getByRole("main").getByRole("button", { name: "Try again" });
    await expect(again).toBeVisible({ timeout: 15_000 });
    await expect(files(page)).toHaveCount(0);
    overrides[`GET ${PIPELINES}/orders_daily`] = { json: other };
    await again.click();
    await expect(files(page).getByText("other.sql")).toBeVisible();
  });

  test("opened again by a name whose lookup waits in a hidden window, no text is opened either", async ({ page }) => {
    const other = { ...ORDERS, id: "pl_other", name: "orders_daily", current_version: 1 };
    const overrides: Overrides = {
      [`GET ${PIPELINES}/orders_daily`]: { json: ORDERS },
      [`GET ${PIPELINES}/pl_other`]: { json: other },
      [`GET ${PIPELINES}/pl_other/versions/1`]: {
        json: { ...version(1, "saved"), files: [{ path: "sql/other.sql", content: "SELECT 'the other'" }] },
      },
    };
    const stubs = await open(page, `${LIST}/orders_daily/edit`, overrides);
    await expect(files(page).getByText("orders.sql")).toBeVisible();
    await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true }).click();
    await expect(files(page)).toHaveCount(0);
    await stubs.settled();
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 60_000));
    overrides[`GET ${PIPELINES}/orders_daily`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    const first = page.waitForResponse((r) => new URL(r.url()).pathname === `${PIPELINES}/orders_daily`);
    await page.goBack();
    await first;
    // Before the second try: that one waits until the window is seen again, as it does without a connection.
    await page.evaluate(() =>
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" }),
    );
    await page.evaluate(() => new Promise((r) => setTimeout(r, 2_000)));
    await expect(files(page)).toHaveCount(0);
    overrides[`GET ${PIPELINES}/orders_daily`] = { json: other };
    await page.evaluate(() => {
      Reflect.deleteProperty(document, "visibilityState");
      window.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(files(page).getByText("other.sql")).toBeVisible();
  });

  test("files read by its id before do not come back once its name says that they may not be read", async ({
    page,
  }) => {
    const overrides: Overrides = {};
    const stubs = await open(page, EDIT, overrides);
    await expect(files(page).getByText("orders.sql")).toBeVisible();
    await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true }).click();
    await expect(files(page)).toHaveCount(0);
    await stubs.settled();
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 20_000));
    overrides[`GET ${PIPELINES}/orders_daily`] = { json: { ...ORDERS, current_version: 4, version: 8 } };
    overrides[`GET ${ONE}/versions/4`] = { json: version(4, "saved") };
    await page.evaluate((href) => {
      const a = document.createElement("a");
      a.href = href;
      a.textContent = "by its name";
      document.querySelector(".k-main")?.append(a);
    }, `${LIST}/orders_daily/edit`);
    await page.getByRole("link", { name: "by its name" }).click();
    await expect(page.getByText("You cannot see the files")).toBeVisible();
    await stubs.settled();
    await expect(files(page)).toHaveCount(0);
  });

  test("files read by its id before do not come back either when its name still tells an older version", async ({
    page,
  }) => {
    const NAMED = `${PIPELINES}/orders_daily`;
    const overrides: Overrides = {
      // The name is read first, and then the id, which has a newer version by then.
      [`GET ${NAMED}`]: { json: { ...ORDERS, current_version: 3 } },
      [`GET ${ONE}/versions/3`]: refusal(503, "KRISHIV_UNAVAILABLE", "Not now."),
      [`GET ${ONE}`]: { json: { ...ORDERS, current_version: 4, version: 8 } },
      [`GET ${ONE}/versions/4`]: { json: { ...version(4, "saved"), files: FILES } },
    };
    const stubs = await open(page, `${LIST}/orders_daily`, overrides);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("orders_daily");
    const go = async (href: string) => {
      await page.evaluate((to) => {
        const a = document.createElement("a");
        a.href = to;
        document.querySelector(".k-main")?.append(a);
        a.click();
        a.remove();
      }, href);
    };
    await page.clock.setFixedTime(new Date(Date.parse(NOW) + 5_000));
    await go(EDIT);
    await expect(files(page).getByText("orders.sql")).toBeVisible();

    overrides[`GET ${ONE}/versions/3`] = { json: version(3, "saved") };
    overrides[`GET ${ONE}/versions/4`] = { json: version(4, "saved") };
    await go(`${LIST}/orders_daily/edit`);
    await expect(page.getByText("You cannot see the files")).toBeVisible();
    await stubs.settled();
    await expect(files(page)).toHaveCount(0);
  });

  test("typed text that is hidden is not left without a question", async ({ page }) => {
    const overrides: Overrides = {};
    const stubs = await open(page, EDIT, overrides);
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await stubs.settled();
    overrides[`GET ${ONE}`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    overrides[`GET ${ONE}/versions/3`] = refusal(403, "KRISHIV_REFUSED", "Refused.");
    await readAgain(page, 60);
    const text = editorText(page, "sql/orders.sql");
    await expect(text).toBeHidden();
    const jobs = page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Jobs", exact: true });
    await jobs.click();
    const ask = page.getByRole("dialog");
    await expect(ask).toBeVisible();
    await ask.getByRole("button", { name: "Stay" }).click();
    await expect(page).toHaveURL(new RegExp(`${EDIT}$`));
    delete overrides[`GET ${ONE}`];
    delete overrides[`GET ${ONE}/versions/3`];
    await readAgain(page, 120);
    await expect(text).toContainText("-- mine");
  });

  test("the text goes when an earlier version comes without its files, also while the newest cannot be read", async ({
    page,
  }) => {
    const overrides: Overrides = {};
    const stubs = await open(page, `${EDIT}?from=2`, overrides);
    await files(page).getByText("orders.sql").click();
    await expect(editorText(page, "sql/orders.sql")).toBeVisible();
    await stubs.settled();
    overrides[`GET ${ONE}/versions/2`] = { json: version(2, "live") };
    overrides[`GET ${ONE}/versions/3`] = refusal(503, "KRISHIV_UNAVAILABLE", "Not now.");
    await readAgain(page, 60);
    await expect(editorText(page, "sql/orders.sql")).toHaveCount(0);
    await expect(page.getByText("sum(amount)")).toHaveCount(0);
  });

  test("a dry run names the problems, and a problem opens its line", async ({ page }) => {
    await open(page, EDIT, {
      [`POST ${ONE}:validate`]: refusal(422, "KRISHIV_PIPELINE_GRAPH_INVALID", "The files have a problem.", {
        problems: [{ message: "The column amount does not exist.", file: "sql/orders.sql", line: 2, column: 13 }],
      }),
    });
    await page.getByRole("button", { name: "Check", exact: true }).click();
    const problems = page.getByRole("region", { name: "Problems", exact: true });
    await problems.getByRole("button", { name: /sql\/orders\.sql, line 2/ }).click();
    await expect(editorText(page, "sql/orders.sql")).toBeFocused();
    await expect(page.getByText("Line 2: The column amount does not exist.")).toBeVisible();
  });

  test("a problem stays with its file when the file gets a new name", async ({ page }) => {
    await open(page, EDIT, {
      [`POST ${ONE}:validate`]: refusal(422, "KRISHIV_PIPELINE_GRAPH_INVALID", "The files have a problem.", {
        problems: [{ message: "The column amount does not exist.", file: "sql/orders.sql", line: 2, column: 13 }],
      }),
    });
    await files(page).getByText("orders.sql").click();
    await page.getByRole("button", { name: "Check", exact: true }).click();
    const problems = page.getByRole("region", { name: "Problems", exact: true });
    await expect(problems.getByRole("button", { name: /sql\/orders\.sql, line 2/ })).toBeVisible();
    await page.getByRole("button", { name: /^More actions/ }).click();
    await page.getByRole("menuitem", { name: "Rename file" }).click();
    const path = page.getByRole("dialog").getByRole("textbox", { name: "Path" });
    await path.fill("sql/sales.sql");
    await path.press("Enter");
    await expect(page.getByText("Line 2: The column amount does not exist.")).toBeVisible();
    await problems.getByRole("button", { name: /sql\/sales\.sql, line 2/ }).click();
    await expect(editorText(page, "sql/sales.sql")).toBeFocused();
  });

  test("a clean dry run fills the datasets", async ({ page }) => {
    await page.setViewportSize({ width: 1920, height: 1080 });
    await open(page, EDIT, { [`POST ${ONE}:validate`]: { json: PLAN } });
    await page.getByRole("button", { name: "Check", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "No problems found." })).toBeVisible();
    await expect(page.getByRole("region", { name: "Datasets" })).toContainText("main.sales.orders_by_day");
  });

  test("the dataset graph opens a dataset, what it reads and what reads it", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await open(page, EDIT, { [`POST ${ONE}:validate`]: { json: PLAN } });
    const show = page.getByRole("button", { name: "Dataset graph" });
    await expect(show).toHaveCount(0);
    await page.getByRole("button", { name: "Check", exact: true }).click();
    await show.click();
    await expect(show).toHaveAttribute("aria-pressed", "true");
    await expect(editorText(page, "sql/orders.sql")).toBeHidden();

    const graph = page.getByRole("region", { name: /^Datasets of / });
    await expect(graph.getByRole("button")).toHaveCount(4);
    await expect(graph.getByRole("button", { name: /^orders\b.*Not in this pipeline/ })).toBeVisible();
    const card = graph.getByRole("button", { name: /^orders_by_day/ });
    await expect(card).toContainText("Definition changed");
    await card.click();

    const datasets = page.getByRole("region", { name: "Datasets", exact: true });
    const row = datasets.getByRole("button", { name: /^main\.sales\.orders_by_day/ });
    await expect(row).toBeFocused();
    await expect(row).toHaveAttribute("aria-expanded", "true");
    await expect(datasets).toContainText("The query changed");
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await datasets.getByRole("button", { name: "orders_raw", exact: true }).click();
    await expect(datasets.getByRole("button", { name: /^main\.sales\.orders_raw/ })).toBeFocused();
    await expect(graph.getByRole("button", { name: /^orders_raw/ })).toHaveAttribute("aria-pressed", "true");
    await datasets.getByRole("button", { name: "orders", exact: true }).click();
    await expect(datasets.getByRole("link", { name: "Open in the catalog" })).toHaveAttribute(
      "href",
      "/w/acme/catalog/main/sales/orders",
    );

    await page.keyboard.press("Escape");
    await expect(datasets).toBeHidden();
    await expect(card).toBeFocused();
    await files(page)
      .getByRole("button", { name: /orders\.sql/ })
      .click();
    await expect(graph).toBeHidden();
    await expect(editorText(page, "sql/orders.sql")).toBeVisible();
  });

  test("the dataset graph keeps unsaved text, and is a table on a phone", async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 780 });
    await open(page, EDIT, { [`POST ${ONE}:validate`]: { json: PLAN } });
    await page.getByRole("button", { name: "Check", exact: true }).click();
    const show = page.getByRole("button", { name: "Dataset graph" });
    await editorText(page, "sql/orders.sql").pressSequentially("-- mine ");
    await show.click();
    await expect(page.getByText("From the last check. The files have changed since.").first()).toBeVisible();
    const table = page.getByRole("table", { name: /^Datasets of / });
    await expect(table.getByRole("row", { name: /^orders_by_day/ })).toContainText("orders_raw");
    await expect(table.getByRole("rowheader", { name: /^orders_by_day/ })).toContainText("Definition changed");
    await expect(table.getByRole("rowheader", { name: /^orders\b.*Not in this pipeline/ })).toBeVisible();
    await fitsEverywhere(page, page.getByRole("main"));
    await page.setViewportSize({ width: 360, height: 780 });
    await table.getByRole("button", { name: "orders_by_day" }).click();
    await expect(page.getByRole("button", { name: /^main\.sales\.orders_by_day/ })).toBeFocused();
    await page.getByRole("button", { name: "Close datasets" }).click();
    await expect(table.getByRole("button", { name: "orders_by_day" })).toBeFocused();
    await show.click();
    await expect(editorText(page, "sql/orders.sql")).toContainText("-- mine");
  });

  test("the wait for a dry run can be stopped", async ({ page }) => {
    await open(page, EDIT);
    let release = () => {};
    const held = new Promise<void>((done) => (release = done));
    await page.route(`**${ONE}:validate`, async (route) => {
      await held;
      await route.fulfill({ json: PLAN }).catch(() => undefined);
    });
    await page.getByRole("button", { name: "Check", exact: true }).click();
    await expect(page.getByText("Dry run in progress…")).toBeVisible();
    await page.getByRole("button", { name: "Cancel", exact: true }).click();
    await expect(page.getByText("You stopped waiting for the dry run.")).toBeVisible();
    release();
  });

  test("a new file needs a path that the server takes", async ({ page }) => {
    await open(page, EDIT);
    await files(page).getByRole("button", { name: "New file" }).click();
    const dialog = page.getByRole("dialog", { name: "New file" });
    const path = dialog.getByRole("textbox", { name: "Path" });
    await path.fill("sql/orders.sql");
    await path.press("Enter");
    await expect(path).toHaveAttribute("aria-invalid", "true");
    await path.fill("sql/refunds.sql");
    await path.press("Enter");
    await expect(dialog).toHaveCount(0);
    await expect(editorText(page, "sql/refunds.sql")).toBeVisible();
    await expect(page.getByText("Unsaved changes")).toBeVisible();
  });

  test("asks before unsaved text is left", async ({ page }) => {
    await open(page, EDIT);
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    const back = page
      .getByRole("main")
      .getByRole("link", { name: /pipeline/i })
      .first();
    await back.click();
    const dialog = page.getByRole("dialog", { name: "Leave without saving?" });
    await dialog.getByRole("button", { name: "Stay" }).click();
    await expect(page).toHaveURL(new RegExp(`${EDIT}$`));
    await back.click();
    await dialog.getByRole("button", { name: "Leave" }).click();
    await expect(page).toHaveURL(new RegExp(`${PAGE}$`));
  });

  test("a session that is over leads out of the editor without a question", async ({ page }) => {
    await open(page, EDIT, {
      [`PATCH ${ONE}`]: refusal(412, "KRISHIV_CONFLICT", "It changed."),
      [`GET ${ONE}`]: [{ json: ORDERS }, refusal(401, "KRISHIV_UNAUTHENTICATED", "Sign in first.")],
    });
    await files(page).getByText("orders.sql").click();
    await type(page, "sql/orders.sql", "-- mine");
    await page.keyboard.press("Control+s");
    await expect(page).toHaveURL(/\/login\?next=/);
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test("starts from an older version, not saved yet", async ({ page }) => {
    await open(page, `${EDIT}?from=2`);
    await expect(page.getByText("The files of version 2, not saved yet.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Save", exact: true })).toBeEnabled();
  });

  test("a managed pipeline is read only", async ({ page }) => {
    await open(page, `${LIST}/pl_devices/edit`);
    await expect(page.getByText("Read only", { exact: true })).toBeVisible();
    await expect(page.getByRole("button", { name: "Save", exact: true })).toHaveCount(0);
    await expect(page.getByRole("button", { name: "See your change" })).toHaveCount(0);
    await page.keyboard.press("Control+s");
    await expect(page.getByRole("status").filter({ hasText: "Read only" })).toBeVisible();
  });

  test("on a phone the file fills the page and the files open over it", async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 780 });
    await open(page, EDIT);
    await expect(files(page)).toBeHidden();
    await page.getByRole("button", { name: "Files", exact: true }).click();
    await files(page).getByText("orders.sql").click();
    await expect(files(page)).toBeHidden();
    await expect(editorText(page, "sql/orders.sql")).toBeVisible();
    await expect(page.getByRole("tab", { name: "orders.sql" })).toBeFocused();
  });

  test("on a phone a closed pane gives the focus back to what opened it", async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 780 });
    await open(page, EDIT);
    const more = page.getByRole("button", { name: /^More actions/ });
    await more.click();
    await page.getByRole("menuitem", { name: "Datasets" }).click();
    await page.getByRole("button", { name: "Close datasets" }).click();
    await expect(more).toBeFocused();

    const problems = page.getByRole("button", { name: /^Problems/ });
    for (const close of ["button", "Escape"]) {
      await problems.click();
      const shut = page.getByRole("button", { name: "Close problems" });
      if (close === "button") await shut.click();
      else {
        await shut.focus();
        await page.keyboard.press("Escape");
      }
      await expect(shut).toBeHidden();
      await expect(problems).toBeFocused();
    }
  });

  test("fits every size", async ({ page }) => {
    await open(page, EDIT);
    await expect(editorText(page, "sql/orders.sql")).toBeVisible();
    await fitsEverywhere(page, page.getByRole("main"));
  });
});

test.describe("your change", () => {
  const see = (page: Page) => page.getByRole("button", { name: "See your change" });
  const start = async (page: Page, overrides: Overrides = {}) => {
    const stubs = await open(page, EDIT, { [`POST ${ONE}:validate`]: { json: PLAN }, ...overrides });
    await see(page).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Your change");
    const change = page.getByRole("main");
    return { stubs, change, go: change.getByRole("button", { name: "Put live", exact: true }) };
  };

  test("waits for a choice, none made for the person, and sends it with the plan", async ({ page }) => {
    const { stubs, change, go } = await start(page, { [`POST ${ONE}:deploy`]: { json: version(3, "live") } });
    await expect(change.getByRole("radio", { checked: true })).toHaveCount(0);
    await expect(change.getByText("1 table still needs a choice below.")).toBeVisible();
    await expect(go).toBeDisabled();
    await change
      .getByRole("radiogroup", { name: "What happens to the rows of main.sales.orders_by_day" })
      .getByRole("radio", { name: /Keep the rows of/ })
      .check();
    await go.click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    const sent = stubs.sent.find((s) => s.path.endsWith(":deploy"));
    expect(sent?.request.postDataJSON()).toEqual({
      decisions: { "main.sales.orders_by_day": "keep" },
      fingerprint: "fp-1",
    });
    expect(sent?.request.headers()["idempotency-key"]).toBeTruthy();
  });

  test("compares with the files that are live, whatever was saved since, also once it is live itself", async ({
    page,
  }) => {
    const live = { ...version(3, "live"), files: FILES };
    let deployed = false;
    const { stubs, change, go } = await start(page, {
      [`POST ${ONE}:validate`]: { json: { ...PLAN, version: 5 } },
      [`GET ${ONE}/versions`]: {
        json: (q: URLSearchParams) => {
          if (deployed)
            return {
              items: [
                version(5, "live", { engine_version: 42 }),
                version(4, "saved"),
                version(2, "superseded", { engine_version: 41 }),
              ],
            };
          return q.has("page_token")
            ? { items: VERSIONS.slice(1) }
            : { items: [version(5, "saved"), version(4, "saved")], next_page_token: "p2" };
        },
      },
      [`GET ${ONE}/versions/5`]: { json: { ...live, number: 5 } },
      [`GET ${ONE}/versions/4`]: { json: { ...live, number: 4, state: "saved" } },
      [`POST ${ONE}:deploy`]: { json: version(5, "live") },
    });
    const diff = page.getByRole("region", { name: "Changes in sql/orders.sql" });
    await expect(diff).toContainText("sum(amount)");
    await change.getByRole("radio", { name: /Keep the rows of/ }).check();
    deployed = true;
    const read = () => stubs.sent.filter((s) => s.method === "GET" && s.path === `${ONE}/versions/5`).length;
    const before = read();
    await go.click();
    await expect(change.getByText("Version 5 is live.")).toBeVisible();
    // The deploy has what is shown read again.
    await expect.poll(read).toBeGreaterThan(before);
    await expect(diff).toContainText("sum(amount)");
  });

  test("compares with a deploy that stopped half-way when the engine has it, not with the live one", async ({
    page,
  }) => {
    const stopped = version(4, "pending", { engine_version: 42 });
    await start(page, {
      [`POST ${ONE}:validate`]: { json: { ...PLAN, version: 5, compared_with: 42 } },
      [`GET ${ONE}/versions`]: { json: { items: [version(5, "saved"), stopped, ...VERSIONS.slice(1)] } },
      [`GET ${ONE}/versions/5`]: { json: { ...version(5, "saved"), files: FILES } },
      [`GET ${ONE}/versions/4`]: {
        json: {
          ...stopped,
          files: FILES.map((f) => ({ ...f, content: f.content.replace("sum(amount)", "max(amount)") })),
        },
      },
    });
    const diff = page.getByRole("region", { name: "Changes in sql/orders.sql" });
    await expect(diff).toContainText("max(amount)");
    await expect(diff).not.toContainText("count(*)");
  });

  test("says when the version in the engine is not one of these", async ({ page }) => {
    await start(page, { [`GET ${ONE}/versions`]: { json: { items: [version(3, "saved"), version(2, "diverged")] } } });
    await expect(page.getByText("The engine has a version that was not deployed from here")).toBeVisible();
  });

  test("its address opened anew shows the files, also after a check", async ({ page }) => {
    await open(page, `${EDIT}?change=1`, { [`POST ${ONE}:validate`]: { json: PLAN } });
    await page.getByRole("button", { name: "Check", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "No problems" })).toBeVisible();
    await expect(files(page)).toBeVisible();
    await see(page).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Your change");
  });

  test("follows a deploy until it ends", async ({ page }) => {
    const { change, go } = await start(page, {
      [`POST ${ONE}:deploy`]: { json: version(3, "pending") },
      [`GET ${ONE}/versions`]: [
        { json: { items: [version(3, "pending"), ...VERSIONS.slice(1)] } },
        { json: { items: [version(3, "failed"), ...VERSIONS.slice(1)] } },
      ],
    });
    await change.getByRole("radio", { name: /Build .* again/ }).check();
    await go.click();
    await expect(change.getByText("It did not go live. State: Deploy failed.")).toBeVisible({ timeout: 10_000 });
  });

  test("a check that is out of date is made again, and the choice with it", async ({ page }) => {
    const { change, go } = await start(page, {
      [`POST ${ONE}:validate`]: [{ json: PLAN }, { json: { ...PLAN, fingerprint: "fp-2" } }],
      [`POST ${ONE}:deploy`]: refusal(409, "KRISHIV_PIPELINE_STATE_DECISION_REQUIRED", "The plan changed."),
    });
    await change.getByRole("radio", { name: /Keep the rows of/ }).check();
    await go.click();
    await expect(change.getByRole("alert")).toContainText("The pipeline changed after this check");
    await change.getByRole("button", { name: "Check again" }).click();
    await expect(change.getByRole("alert")).toHaveCount(0);
    await expect(change.getByRole("radio", { checked: true })).toHaveCount(0);
    await expect(go).toBeDisabled();
  });

  // Nothing to choose: the plan's fingerprint alone keeps a version someone saved meanwhile from going live.
  const CLEAR = { ...PLAN, datasets: PLAN.datasets.map((d) => ({ ...d, decisions: [] })) };
  const deploys = (stubs: Awaited<ReturnType<typeof start>>["stubs"]) =>
    stubs.sent.filter((s) => s.path.endsWith(":deploy")).map((s) => s.request);

  test("a version saved after the check is not deployed unseen", async ({ page }) => {
    const { stubs, change, go } = await start(page, {
      [`POST ${ONE}:validate`]: [{ json: CLEAR }, { json: { ...CLEAR, fingerprint: "fp-2" } }],
      [`POST ${ONE}:deploy`]: [
        refusal(409, "KRISHIV_PLAN_STALE", "The pipeline changed since this plan was made."),
        { json: version(3, "live") },
      ],
    });
    await go.click();
    await expect(change.getByRole("alert")).toContainText("The pipeline changed after this check");
    await expect(go).toHaveCount(0);
    await change.getByRole("button", { name: "Check again" }).click();
    await go.click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    expect(deploys(stubs).map((r) => r.postDataJSON() as unknown)).toEqual([
      { fingerprint: "fp-1" },
      { fingerprint: "fp-2" },
    ]);
  });

  test("a check that fails from here leads back to the files, so its problem shows", async ({ page }) => {
    const { change, go } = await start(page, {
      [`POST ${ONE}:validate`]: [
        { json: CLEAR },
        refusal(422, "KRISHIV_PIPELINE_GRAPH_INVALID", "The files have a problem.", {
          problems: [{ message: "The column amount does not exist.", file: "sql/orders.sql", line: 2, column: 13 }],
        }),
      ],
      [`POST ${ONE}:deploy`]: refusal(409, "KRISHIV_PLAN_STALE", "The pipeline changed."),
    });
    await go.click();
    await change.getByRole("button", { name: "Check again" }).click();
    await expect(page).toHaveURL(/\/edit$/);
    await expect(page.getByRole("button", { name: /The column amount does not exist/ })).toBeVisible();
  });

  test("another deploy in progress can be waited for", async ({ page }) => {
    const { change, go } = await start(page, {
      [`POST ${ONE}:validate`]: { json: CLEAR },
      [`POST ${ONE}:deploy`]: [
        refusal(409, "KRISHIV_PIPELINE_DEPLOY_RUNNING", "A deploy runs."),
        { json: version(3, "live") },
      ],
    });
    await go.click();
    await expect(change.getByRole("alert")).toContainText("Another change of this pipeline is going live.");
    await change.getByRole("button", { name: "Try again" }).click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
  });

  for (const [what, status, name, message, details] of [
    [
      "a table in the way",
      409,
      "KRISHIV_PIPELINE_TARGET_EXISTS",
      "A table has the name.",
      { datasets: ["main.sales.x"] },
    ],
    ["someone else's Python code", 403, "KRISHIV_PIPELINE_USER_CODE_REQUIRES_OWNER", "Only Ada may deploy it.", {}],
    ["a check it cannot run", 422, "KRISHIV_PIPELINE_CHECK_ACTION_UNSUPPORTED", "The check of x cannot stop.", {}],
    ["a flow it cannot run", 422, "KRISHIV_PIPELINE_FLOW_UNSUPPORTED", "The flow of x is not supported.", {}],
  ] as const) {
    test(`${what} is said, and the same deploy is not offered again`, async ({ page }) => {
      const { change, go } = await start(page, {
        [`POST ${ONE}:validate`]: { json: CLEAR },
        [`POST ${ONE}:deploy`]: refusal(status, name, message, details),
      });
      await go.click();
      await expect(change.getByRole("alert")).toContainText(message);
      await expect(go).toHaveCount(0);
      if ("datasets" in details)
        await expect(change.getByRole("list", { name: "Tables in the way" })).toHaveText(/main\.sales\.x/);
      await change.getByRole("button", { name: "Back to the files" }).click();
      await see(page).click();
      await expect(go).toBeEnabled();
      await expect(change.getByRole("alert")).toHaveCount(0);
    });
  }

  test("a try after a lost answer is the same deploy, and a later one is another", async ({ page }) => {
    const { stubs, change, go } = await start(page, { [`POST ${ONE}:validate`]: { json: CLEAR } });
    let calls = 0;
    await page.route(`**${ONE}:deploy`, async (route) => {
      calls += 1;
      if (calls === 1) await route.abort("connectionreset");
      else await route.fulfill({ json: version(3, "live") });
    });
    const keys: (string | undefined)[] = [];
    page.on("request", (r) => {
      if (r.url().endsWith(":deploy")) keys.push(r.headers()["idempotency-key"]);
    });
    await go.click();
    await expect(change.getByRole("alert")).toBeVisible();
    await go.click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    await change.getByRole("button", { name: "Back to the files" }).click();
    await see(page).click();
    await go.click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    expect(keys).toHaveLength(3);
    expect(keys[0]).toBeTruthy();
    expect(keys[1]).toBe(keys[0]);
    expect(keys[2]).not.toBe(keys[0]);
    expect(deploys(stubs)).toHaveLength(0);
  });

  test("goes over changes made in the engine only when told to", async ({ page }) => {
    const { stubs, change, go } = await start(page, {
      [`POST ${ONE}:deploy`]: [
        refusal(409, "KRISHIV_PIPELINE_VERSION_DIVERGED", "The engine holds other files."),
        { json: version(3, "live") },
      ],
    });
    await change.getByRole("radio", { name: /Keep the rows of/ }).check();
    await go.click();
    await expect(go).toBeDisabled();
    await change.getByRole("checkbox", { name: "Go over those changes" }).check();
    await go.click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    const last = stubs.sent.filter((s) => s.path.endsWith(":deploy")).at(-1);
    expect(last?.request.postDataJSON()).toMatchObject({ accept_diverged: true });
  });

  test("a deploy that stopped half-way is resumed", async ({ page }) => {
    const { stubs, change, go } = await start(page, {
      [`POST ${ONE}:deploy`]: refusal(409, "KRISHIV_PIPELINE_DEPLOY_INTERRUPTED", "A deploy stopped."),
      [`POST ${ONE}:resume-deploy`]: { json: version(3, "live") },
    });
    await change.getByRole("radio", { name: /Keep the rows of/ }).check();
    await go.click();
    await change.getByRole("button", { name: "Resume" }).click();
    await expect(change.getByText("Version 3 is live.")).toBeVisible();
    expect(stubs.sent.filter((s) => s.path.endsWith(":resume-deploy"))).toHaveLength(1);
  });

  test("a stopped deploy that ended meanwhile asks for a new check", async ({ page }) => {
    const { change, go } = await start(page, {
      [`POST ${ONE}:validate`]: { json: CLEAR },
      [`POST ${ONE}:deploy`]: refusal(409, "KRISHIV_PIPELINE_DEPLOY_INTERRUPTED", "A deploy stopped."),
      [`POST ${ONE}:resume-deploy`]: refusal(409, "KRISHIV_PIPELINE_NO_OPEN_DEPLOY", "No deploy is open."),
    });
    await go.click();
    await change.getByRole("button", { name: "Resume" }).click();
    await expect(change.getByRole("alert")).toContainText("The earlier change has ended meanwhile.");
    await change.getByRole("button", { name: "Check again" }).click();
    await expect(go).toBeEnabled();
  });

  test("a server that cannot deploy yet says so", async ({ page }) => {
    await open(page, EDIT, {
      [`POST ${ONE}:validate`]: refusal(
        409,
        "KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE",
        "This server cannot deploy pipelines yet.",
      ),
    });
    await see(page).click();
    await expect(page.getByText("This server cannot deploy pipelines yet.")).toBeVisible();
    await expect(page).toHaveURL(/\/edit$/);
  });

  test("says what happens to each table, and shows the changed lines and who reads them", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const { change } = await start(page);
    await expect(page).toHaveTitle(/^Your change/);
    const tables = change.getByRole("region", { name: "What happens to the tables" });
    await expect(tables.getByRole("listitem")).toHaveCount(PLAN.datasets.length);
    await expect(tables.getByRole("listitem").last()).toContainText("Stays as it is");
    const beside = page.getByRole("complementary").last();
    await expect(beside.locator(".k-diff").first()).toBeVisible();
    await expect(beside.getByRole("heading", { name: "Who reads this table" })).toBeVisible();
  });

  test("the browser's Back leads to the files as they were left, Forward to the change", async ({ page }) => {
    const { change } = await start(page);
    await change.getByRole("radio", { name: /Keep the rows of/ }).check();
    await page.goBack();
    await expect(page).toHaveURL(/\/edit$/);
    await expect(see(page)).toBeVisible();
    await page.goForward();
    await expect(change.getByRole("radio", { name: /Keep the rows of/ })).toBeChecked();
    // Without a check there is no change to show: the files.
    await page.reload();
    await expect(see(page)).toBeVisible();
  });

  test("fits every size", async ({ page }) => {
    const { change } = await start(page);
    await fitsEverywhere(page, change);
  });
});
