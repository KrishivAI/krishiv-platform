// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The list of computes: a row each, the details of one beside it, Start and Stop, and a change of size or idle stop.
import { expect, test, type Page } from "@playwright/test";
import { CAPABILITIES_CREATE_COMPUTE, COMPUTES, NOW, queryRow, SIZES, stubApi, USAGE, type Overrides } from "./stubs";
import { fitsEverywhere } from "./widths";
import { ERROR } from "./auth-helpers";
import { open } from "./computes-page";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = `GET ${WS}/computes`;
const [ETL, , BI] = COMPUTES.items as [(typeof COMPUTES.items)[0], unknown, (typeof COMPUTES.items)[0]];
const MAKER: Overrides = { [`GET ${WS}/me/capabilities`]: { json: CAPABILITIES_CREATE_COMPUTE } };
const CMP = "cmp_01jcn6r7brfjfrrtbebpymsthg";
const PHONE = { width: 390, height: 844 };

const only = (...items: unknown[]): Overrides => ({ [LIST]: { json: { items } } });
const rows = (page: Page) => page.getByRole("main").getByRole("listitem");
const pick = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true });
const side = (page: Page, name: string) => page.getByRole("complementary", { name });

test("a row says what each compute does now, and its size", async ({ page }) => {
  await open(page, "/w/acme/computes");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Computes");
  await expect(rows(page)).toHaveCount(3);
  await expect(rows(page).nth(0)).toContainText("etl-m");
  await expect(rows(page).nth(0)).toContainText("Running, 1 query now, 1 waits");
  await expect(rows(page).nth(0)).toContainText("M");
  await expect(rows(page).nth(1)).toContainText("Running");
  await expect(rows(page).nth(2)).toContainText("Stopped");
  // No CREATE COMPUTE: no New compute.
  await expect(page.getByRole("button", { name: "New compute" })).toHaveCount(0);
});

test("the details of a compute stand beside the list, and close gives the focus back to its row", async ({ page }) => {
  const running = queryRow({
    query_id: "q_1",
    state: "running",
    compute_id: "01932a6c-1d78-7c9f-8c69-6e5dbd4cea30",
    statement_text: "SELECT 'now'",
    submitted_at: "2026-11-28T17:40:00Z",
  });
  await open(page, "/w/acme/computes", {
    // The ids as the server writes them, the same in every answer.
    ...only({ ...ETL, id: CMP }, ...COMPUTES.items.slice(1)),
    [`GET ${WS}/queries`]: { json: { items: [running] } },
    [`GET ${WS}/usage`]: {
      json: {
        ...USAGE,
        group_by: ["compute"],
        groups: [{ ...USAGE.totals, kind: "value", compute: CMP, core_hours: 41.26 }],
      },
    },
    [`GET ${WS}/grants`]: {
      json: {
        object: `compute/${CMP}`,
        owner: { id: "usr_asha", kind: "user", name: "Asha Rao" },
        items: [
          { id: "g1", grantee: { id: "grp_1", kind: "group", name: "analysts" }, verb: "USE", source: "direct" },
          { id: "g2", grantee: { id: "grp_2", kind: "group", name: "guests" }, verb: "SELECT", source: "direct" },
        ],
        warnings: [],
      },
    },
  });
  await pick(page, "etl-m").click();
  await expect(page).toHaveURL(/\/computes\?open=etl-m$/);
  const details = side(page, "etl-m");
  await expect(details.getByRole("term")).toHaveText([
    "State",
    "Size",
    "Stops when idle for",
    "Used in November",
    "Can use it",
  ]);
  await expect(details.getByRole("definition")).toHaveText([
    "Running, 1 query now, 1 waits",
    "M, 16 cores and 64 GB",
    "15 minutes",
    "41.3 core hours",
    "Asha Rao and analysts",
  ]);
  // The query of this compute and session: the engine's id alone may be another's.
  await expect(details.getByRole("link", { name: /SELECT 'now'/ })).toHaveAttribute(
    "href",
    `/w/acme/queries/q_1?compute=${running.compute_id}&session=${running.session_id}`,
  );
  await expect(details.getByRole("link", { name: "Connect a program" })).toHaveAttribute(
    "href",
    "/w/acme/computes/etl-m",
  );
  await expect(pick(page, "etl-m")).toHaveAttribute("aria-current", "true");
  // Another row takes its place, and one step back leaves the page of the list.
  await pick(page, "bi").click();
  await expect(side(page, "bi").getByRole("button", { name: "Start" })).toBeVisible();
  await side(page, "bi")
    .getByRole("button", { name: /^Close/ })
    .click();
  await expect(page).toHaveURL(/\/computes$/);
  await expect(pick(page, "bi")).toBeFocused();
});

test("what the person may not read is left out of the details", async ({ page }) => {
  await open(page, "/w/acme/computes?open=etl-m", {
    [`GET ${WS}/usage`]: { status: 403, json: ERROR("forbidden") },
    [`GET ${WS}/grants`]: { status: 403, json: ERROR("forbidden") },
  });
  await expect(side(page, "etl-m").getByRole("term")).toHaveText(["State", "Size", "Stops when idle for"]);
  await expect(side(page, "etl-m").getByRole("alert")).toHaveCount(0);
});

test("on a phone the details are a page with the way back and the buttons in the bar", async ({ page }) => {
  await page.setViewportSize(PHONE);
  await open(page, "/w/acme/computes");
  await pick(page, "etl-m").click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("etl-m");
  await expect(rows(page).getByText("default")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeInViewport({ ratio: 1 });
  await expect(page.getByRole("button", { name: "Change", exact: true })).toBeInViewport({ ratio: 1 });
  await page.getByRole("main").getByRole("link", { name: "Computes" }).click();
  await expect(rows(page)).toHaveCount(3);
});

test("a compute that is not in the list says so", async ({ page }) => {
  await open(page, "/w/acme/computes?open=secret");
  await expect(side(page, "secret")).toContainText("This compute is not here");
  await expect(side(page, "secret").getByRole("button", { name: /^(Start|Stop|Change)$/ })).toHaveCount(0);
});

test("one who may only use it sees no Stop, no Start and no Change", async ({ page }) => {
  await open(page, "/w/acme/computes?open=etl-m", only({ ...ETL, privileges: ["USE"] }));
  await expect(side(page, "etl-m").getByRole("term").first()).toBeVisible();
  await expect(side(page, "etl-m").getByRole("button", { name: /^(Start|Stop|Change)$/ })).toHaveCount(0);
});

test("stop a running compute: the confirm says what happens to queries and results, then :stop", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes?open=etl-m");
  await side(page, "etl-m").getByRole("button", { name: "Stop", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Stop etl-m?" });
  await fitsEverywhere(page, dialog, { modal: true });
  await expect(dialog).toContainText("1 query is running now.");
  await expect(dialog).toContainText("a short time to finish and are then ended. Open results are lost.");
  await expect(dialog).toContainText("It stays stopped until someone presses Start.");
  await dialog.getByRole("button", { name: "Stop" }).click();
  await expect(dialog).toBeHidden();
  await expect
    .poll(() => stubs.sent.some((s) => s.method === "POST" && s.path.endsWith("/computes/etl-m:stop")))
    .toBe(true);
  // The list is read again after the stop.
  await expect
    .poll(() => stubs.sent.filter((s) => s.method === "GET" && s.path === `${WS}/computes`).length)
    .toBeGreaterThan(1);
});

test("a start that the server refuses says why", async ({ page }) => {
  await open(page, "/w/acme/computes?open=bi", {
    [`POST ${WS}/computes/bi:start`]: {
      status: 409,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_STOPPED",
          message: "The install's budget of 32 vCPU is used.",
          support_id: "req_1",
        },
      },
    },
  });
  await side(page, "bi").getByRole("button", { name: "Start" }).click();
  await expect(side(page, "bi").getByRole("alert")).toContainText("bi did not start now");
  await expect(side(page, "bi").getByRole("alert")).toContainText("The install's budget of 32 vCPU is used.");
});

test("a compute that waits to start says what for, and keeps the server's words for support", async ({ page }) => {
  const waiting = {
    ...BI,
    state: "starting",
    start_refusal: null,
    start_waiting: {
      reason: "backend_unavailable",
      message: "the backend is unavailable: port_range_exhausted",
      since: "2026-11-28T17:30:00Z",
    },
  };
  await open(page, "/w/acme/computes?open=bi", only(ETL, waiting));
  await expect(rows(page).nth(1)).toContainText("This server already runs as many computes as it can.");
  const details = side(page, "bi");
  const words = details.getByText("port_range_exhausted");
  await expect(words).toBeHidden();
  await details.getByText("Details for support").click();
  await expect(words).toBeVisible();
});

test("a compute that failed says what it means, and keeps the server's words for support", async ({ page }) => {
  const failed = {
    ...BI,
    state: "failed",
    start_refusal: null,
    last_failure: { reason: "start_timeout", message: "no answer on port 15002", at: "2026-11-28T17:30:00Z" },
  };
  await open(page, "/w/acme/computes?open=bi", only(ETL, failed));
  await expect(rows(page).nth(1)).toContainText(/Did not start /);
  const details = side(page, "bi");
  await expect(details.getByRole("heading", { name: "bi did not start" })).toBeVisible();
  await expect(details).toContainText("It was not ready in time.");
  await expect(details.getByText("no answer on port 15002")).toBeHidden();
  await details.getByText("Details for support").click();
  await expect(details.getByText("no answer on port 15002")).toBeVisible();
  await details.getByRole("button", { name: "Change size" }).click();
  await expect(page.getByRole("dialog", { name: "Change bi" })).toBeVisible();
});

test("a list of two pages shows every compute: the list and the picker", async ({ page }) => {
  const extra = { ...BI, id: "cmp-9", name: "late-page" };
  await page.clock.setFixedTime(new Date(NOW));
  await stubApi(page);
  await page.route(`**${WS}/computes?*`, async (route) => {
    const q = new URL(route.request().url()).searchParams;
    if (q.get("page_token") === "p2") await route.fulfill({ json: { items: [extra] } });
    else await route.fulfill({ json: { items: COMPUTES.items, next_page_token: "p2" } });
  });
  // This route answers the picker's read too, so the stubs' `settled` never sees it: wait on the page instead.
  await page.goto("/w/acme/computes");
  await expect(rows(page)).toHaveCount(COMPUTES.items.length + 1);
  await expect(pick(page, "late-page")).toBeVisible();
  await page.goto("/w/acme/sql");
  await page.getByRole("button", { name: /Change compute$/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /^late-page/ })).toBeVisible();
});

test("a compute that the server made for one run stands apart", async ({ page }) => {
  const made = { ...BI, id: "cmp-7", name: `job-0190a1b2c3d47abc8${"0a".repeat(7)}1`, kind: "job" };
  await open(page, "/w/acme/computes", only(...COMPUTES.items, made));
  const part = page.getByRole("region", { name: "Made for a run" });
  await expect(part.getByRole("listitem")).toHaveCount(1);
  await expect(part).toContainText(made.name);
});

test("with one compute the page says what a second one is for, to those who may add it", async ({ page }) => {
  const line = page.getByText("Use a second compute to keep jobs away from people's queries.");
  await open(page, "/w/acme/computes", { ...only(ETL), ...MAKER });
  await expect(line).toBeVisible();
  await expect(page.getByRole("button", { name: "New compute" })).toBeVisible();
  await fitsEverywhere(page, page.getByRole("main"));
  await open(page, "/w/acme/computes", only(ETL));
  await expect(pick(page, "etl-m")).toBeVisible();
  await expect(line).toHaveCount(0);
  await open(page, "/w/acme/computes", MAKER);
  await expect(pick(page, "etl-m")).toBeVisible();
  await expect(line).toHaveCount(0);
});

test("no compute, and a list that cannot be read, say so", async ({ page }) => {
  await open(page, "/w/acme/computes", { ...only(), ...MAKER });
  await expect(page.getByRole("heading", { name: "No computes yet" })).toBeVisible();
  await expect(page.getByRole("button", { name: "New compute" })).toHaveCount(1);
  await open(page, "/w/acme/computes", { [LIST]: { status: 500, json: ERROR("internal") } });
  await expect(page.getByRole("alert")).toBeVisible({ timeout: 15_000 });
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
});

test.describe("Change", () => {
  const AT = `${WS}/computes/etl-m`;
  async function change(page: Page, overrides: Overrides = {}) {
    const stubs = await open(page, "/w/acme/computes?open=etl-m", overrides);
    await side(page, "etl-m").getByRole("button", { name: "Change", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Change etl-m" });
    await expect(dialog.getByRole("radio", { name: /^M\b/ })).toBeChecked();
    return { stubs, dialog };
  }

  test("sends the idle stop with If-Match and then the size", async ({ page }) => {
    const { stubs, dialog } = await change(page, {
      [`PATCH ${AT}`]: { json: { ...ETL, idle_timeout: null, generation: 8 } },
    });
    await fitsEverywhere(page, dialog, { modal: true });
    await expect(dialog.getByLabel("Stops when idle for")).toHaveValue("900");
    await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
    await expect(dialog.getByText("It starts again with the new size.")).toHaveCount(0);
    await dialog.getByRole("radio", { name: /^S\b/ }).check();
    await expect(dialog.getByText(/^It starts again with the new size\./)).toBeVisible();
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toBeHidden();
    const sent = stubs.sent.filter((s) => s.path.startsWith(AT) && s.method !== "GET");
    expect(sent.map((s) => `${s.method} ${s.path.slice(AT.length)}`)).toEqual(["PATCH ", "POST :resize"]);
    expect(sent[0]?.request.headers()["if-match"]).toBe('"7"');
    expect(sent[0]?.request.postDataJSON()).toEqual({ idle_timeout: null });
    expect(sent[1]?.request.postDataJSON()).toEqual({ size: "S" });
  });

  test("a size that the server refuses is said at the sizes and takes the focus", async ({ page }) => {
    const { stubs, dialog } = await change(page, {
      [`POST ${AT}:resize`]: {
        status: 400,
        json: {
          error: {
            code: "KRISHIV_COMPUTE_SIZE_NOT_ALLOWED",
            message: "The size S is not allowed here.",
            support_id: "req_4",
          },
        },
      },
    });
    await dialog.getByRole("radio", { name: /^S\b/ }).check();
    await dialog.getByRole("button", { name: "Save" }).click();
    const sizes = dialog.getByRole("radiogroup", { name: "Size" });
    await expect(sizes).toContainText("The size S is not allowed here.");
    await expect(sizes).toBeFocused();
    // Nothing else had changed: no second request.
    expect(stubs.sent.filter((s) => s.method === "PATCH")).toEqual([]);
  });

  test("a change by someone else in between keeps what was picked and says theirs", async ({ page }) => {
    const patch = { status: 412, json: ERROR("conflict") as unknown };
    const { stubs, dialog } = await change(page, {
      [`PATCH ${AT}`]: patch,
      [`GET ${AT}`]: [{ json: ETL }, { json: { ...ETL, idle_timeout: 3600, generation: 9 } }],
    });
    await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toContainText("Someone else changed this just now to: 1 hour. Check yours, then save again.");
    await expect(dialog.getByLabel("Stops when idle for")).toBeFocused();
    await expect(dialog.getByRole("option", { name: "Never" })).toHaveJSProperty("selected", true);
    Object.assign(patch, { status: 200, json: { ...ETL, idle_timeout: null, generation: 10 } });
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toHaveCount(0);
    await expect.poll(() => stubs.sent.filter((s) => s.method === "PATCH").length).toBe(2);
    expect(stubs.sent.filter((s) => s.method === "PATCH")[1]?.request.headers()["if-match"]).toBe('"9"');
  });

  test("another admin's new size stays when only the idle stop is changed here", async ({ page }) => {
    for (const first of [200, 412]) {
      const fresh = { ...ETL, size: "L", generation: 9 };
      let patches = 0;
      const { stubs, dialog } = await change(page, { [`GET ${AT}`]: { json: fresh } });
      await page.route(`**${AT}`, async (route) => {
        if (route.request().method() !== "PATCH") return route.fallback();
        patches++;
        if (first === 412 && patches === 1) return route.fulfill({ status: 412, json: ERROR("conflict") });
        return route.fulfill({ json: { ...fresh, idle_timeout: null, generation: 10 } });
      });
      await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
      await dialog.getByRole("button", { name: "Save" }).click();
      await expect(dialog).toHaveCount(0);
      expect(patches).toBe(first === 412 ? 2 : 1);
      expect(stubs.sent.filter((s) => s.path.endsWith(":resize"))).toEqual([]);
      await page.unrouteAll();
    }
  });

  test("a size that two people changed is asked again, and the idle stop that only they changed stays", async ({
    page,
  }) => {
    const { stubs, dialog } = await change(page, {
      [`GET ${AT}`]: { json: { ...ETL, size: "L", idle_timeout: 3600, generation: 9 } },
    });
    await dialog.getByRole("radio", { name: /^S\b/ }).check();
    await dialog.getByRole("button", { name: "Save" }).click();
    const sizes = dialog.getByRole("radiogroup", { name: "Size" });
    await expect(sizes).toContainText("Someone else changed this just now to: L. Check yours, then save again.");
    await expect(sizes).toBeFocused();
    await expect(dialog.getByRole("radio", { name: /^S\b/ })).toBeChecked();
    await expect(dialog.getByLabel("Stops when idle for")).toHaveValue("3600");
    const changes = () => stubs.sent.filter((s) => s.path.startsWith(AT) && s.method !== "GET");
    expect(changes()).toEqual([]);
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog).toHaveCount(0);
    expect(changes().map((s) => `${s.method} ${s.path.slice(AT.length)}`)).toEqual(["POST :resize"]);
    expect(changes()[0]?.request.postDataJSON()).toEqual({ size: "S" });
  });

  test("another compute that has the name by now gets nothing", async ({ page }) => {
    const { stubs, dialog } = await change(page, {
      [`GET ${AT}`]: { json: { ...ETL, id: "cmp_another" } },
      [`PATCH ${AT}`]: { json: { ...ETL, id: "cmp_another", idle_timeout: null } },
    });
    await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
    await dialog.getByRole("radio", { name: /^S\b/ }).check();
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog.getByRole("alert")).toContainText("another one has its name now");
    expect(stubs.sent.filter((s) => s.path.startsWith(AT) && s.method !== "GET")).toEqual([]);
  });

  test("another compute that takes the name while the idle stop is saved is not resized", async ({ page }) => {
    const { stubs, dialog } = await change(page, {
      [`GET ${AT}`]: { json: ETL },
      [`PATCH ${AT}`]: { json: { ...ETL, id: "cmp_another", idle_timeout: null } },
    });
    await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
    await dialog.getByRole("radio", { name: /^S\b/ }).check();
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog.getByRole("alert")).toContainText(
      "another one is named etl-m now. That one got the new idle time",
    );
    await expect(dialog.getByRole("alert")).not.toContainText("Nothing was changed");
    expect(stubs.sent.filter((s) => s.path.endsWith(":resize"))).toEqual([]);
  });

  test("nothing can be picked while the save runs", async ({ page }) => {
    const { stubs, dialog } = await change(page, { [`GET ${AT}`]: { json: ETL } });
    let go = () => {};
    const held = new Promise<void>((r) => (go = r));
    await page.route(`**${AT}`, async (route) => {
      if (route.request().method() !== "PATCH") return route.fallback();
      await held;
      return route.fulfill({ json: { ...ETL, idle_timeout: null, generation: 8 } });
    });
    await dialog.getByLabel("Stops when idle for").selectOption({ label: "Never" });
    await dialog.getByRole("button", { name: "Save" }).click();
    await expect(dialog.getByRole("radio", { name: /^S\b/ })).toBeDisabled();
    await expect(dialog.getByLabel("Stops when idle for")).toBeDisabled();
    go();
    await expect(dialog).toHaveCount(0);
    expect(stubs.sent.filter((s) => s.path.endsWith(":resize"))).toEqual([]);
  });

  test("a size that is no longer offered stays for the compute that has it", async ({ page }) => {
    const { dialog } = await change(page, {
      [`GET ${WS}/compute-sizes`]: {
        json: { items: SIZES.items.map((s) => ({ ...s, available: s.name === "XS" })) },
      },
    });
    await expect(dialog.getByRole("radio")).toHaveCount(2);
  });
});
