// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Sharing the rows of a query: the dialog on the SQL page (its checks, one share however often the same form is sent,
// the copy and its link), the lists of shared results and ending a share, the page that shows the rows to the people
// they are shared with, and the switch in the workspace's settings.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOW, runningClock, stubApi, type Overrides, type Stubs } from "./stubs";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const SHARES = `${W}/result-shares`;
const ONE = `${SHARES}/rsh_1`;
const SETTING = `${W}/settings/results.sharing_enabled`;
const COLUMNS = [
  { name: "device_id", type: "string" },
  { name: "region", type: "string" },
  { name: "late_readings", type: "bigint" },
];
const ROWS = [
  ["dev-04417", "eu-west", "312"],
  ["dev-07730", null, "201"],
  ["dev-03302", "ap-south", "9223372036854775807"],
];
const STATEMENT = {
  id: "st-1",
  state: "succeeded",
  compute: "default",
  submitted_at: NOW,
  row_count: 3,
  elapsed_ms: 1400,
};
const ASHA = { kind: "person", id: "m-1", name: "Asha Rao" };
const MEERA = { kind: "person", id: "usr_meera", name: "Meera Kapoor" };
const share = (state: string, extra: Record<string, unknown> = {}) => ({
  id: "rsh_1",
  title: "Late devices in November",
  state,
  shared_by: ASHA,
  people: [MEERA],
  columns: COLUMNS,
  row_count: 3,
  ran_at: NOW,
  created_at: NOW,
  ends_at: "2026-12-05T17:41:00Z",
  ...extra,
});
const calls = (stubs: Stubs, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path).map((s) => s.request);

/** The SQL page with the result of a query, and the share dialog open on it. */
async function openDialog(page: Page, overrides: Overrides = {}) {
  await runningClock(page);
  const stubs = await stubApi(page, {
    [`POST ${W}/statements`]: { json: STATEMENT },
    [`GET ${W}/statements/st-1`]: { json: STATEMENT },
    [`GET ${W}/statements/st-1/result`]: { json: { columns: COLUMNS, rows: ROWS } },
    [`GET ${W}/principals`]: { json: { items: [{ ...MEERA, email: "meera.kapoor@example.com" }] } },
    ...overrides,
  });
  await page.goto("/w/acme/sql");
  await stubs.settled();
  await page.getByRole("textbox", { name: "SQL statement" }).click();
  await page.keyboard.press("Control+a");
  await page.keyboard.insertText("SELECT device_id, region, late_readings FROM main.sales.late");
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await page.getByRole("button", { name: "Share results" }).click();
  const dialog = page.getByRole("dialog", { name: "Share results" });
  await expect(dialog).toBeVisible();
  return { stubs, dialog };
}
type Dialog = Awaited<ReturnType<typeof openDialog>>["dialog"];
const send = (dialog: Dialog) => dialog.getByRole("button", { name: "Share results" }).click();
async function fill(dialog: Dialog) {
  await dialog.getByLabel("Title").fill("Late devices in November");
  await dialog.getByLabel("People", { exact: true }).fill("Meera");
  await dialog.getByRole("checkbox", { name: /Meera Kapoor/ }).check();
}

test("the form says what is missing and puts the cursor there", async ({ page }) => {
  const { stubs, dialog } = await openDialog(page);
  await expect(dialog).toContainText("3 rows, 3 columns.");
  await send(dialog);
  await expect(dialog.getByText("Give the share a title.")).toBeVisible();
  await expect(dialog.getByText("Choose at least one person.")).toBeVisible();
  await expect(dialog.getByLabel("Title")).toBeFocused();
  await dialog.getByLabel("Title").fill("x".repeat(201));
  await send(dialog);
  await expect(dialog.getByText("Use 200 characters or fewer.")).toBeVisible();
  await dialog.getByLabel("Title").fill("Late devices");
  await send(dialog);
  await expect(dialog.getByLabel("People", { exact: true })).toBeFocused();
  await fill(dialog);
  await dialog.getByLabel("Ends").fill("2027-02-01T10:00");
  await send(dialog);
  await expect(dialog.getByText("Choose a time from one hour to 30 days from now.")).toBeVisible();
  await expect(dialog.getByLabel("Ends")).toBeFocused();
  expect(calls(stubs, "POST", SHARES)).toHaveLength(0);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("button", { name: "Share results" })).toBeFocused();
});

test("only other people can be chosen", async ({ page }) => {
  const { dialog } = await openDialog(page, {
    [`GET ${W}/principals`]: {
      json: {
        items: [
          { ...ASHA, email: "asha@example.com" },
          { ...MEERA, email: "meera@example.com" },
          { kind: "team", id: "team_1", name: "analytics" },
          { kind: "service_principal", id: "sp_1", name: "ci-deploy" },
        ],
      },
    },
  });
  await dialog.getByLabel("People", { exact: true }).fill("a");
  await expect(dialog.getByRole("checkbox")).toHaveCount(1);
  await expect(dialog.getByRole("checkbox", { name: "Meera Kapoor meera@example.com" })).toBeVisible();
});

test("a share is copied, then its link is given", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const { stubs, dialog } = await openDialog(page, {
    [`POST ${SHARES}`]: { status: 202, json: share("copying") },
    [`GET ${ONE}`]: [{ json: share("copying") }, { json: share("ready") }],
  });
  await fill(dialog);
  await send(dialog);
  await expect(dialog.getByText("Copying the rows. You can close this; the copy continues.")).toBeVisible();
  await page.clock.fastForward(2_500);
  await expect(dialog.getByText("The results are shared.")).toBeVisible();
  const link = `${new URL(page.url()).origin}/w/acme/files/results/rsh_1`;
  await expect(dialog.getByLabel("Link to the shared results")).toHaveValue(link);
  await dialog.getByRole("button", { name: "Copy link" }).click();
  await expect(dialog.getByText("Link copied.")).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(link);
  const [post, ...more] = calls(stubs, "POST", SHARES);
  expect(more).toHaveLength(0);
  const { people, ends_at, ...rest } = post?.postDataJSON() as { people: string[]; ends_at: string };
  expect(rest).toEqual({ statement_id: "st-1", title: "Late devices in November" });
  expect(people).toHaveLength(1);
  // Seven days from now, to the minute the field shows.
  expect(Math.abs(Date.parse(ends_at) - Date.parse(NOW) - 7 * 86_400_000)).toBeLessThan(120_000);
});

test("the same form sent again is the same share; after a failed copy it is a new one", async ({ page }) => {
  const { stubs, dialog } = await openDialog(page, {
    [`POST ${SHARES}`]: [
      { status: 503, json: ERROR("KRISHIV_PLATFORM_UNAVAILABLE") },
      { status: 202, json: share("copying") },
    ],
    [`GET ${ONE}`]: { json: share("failed", { end_reason: "too_large" }) },
  });
  const keys = () => calls(stubs, "POST", SHARES).map((r) => r.headers()["idempotency-key"]);
  await fill(dialog);
  await send(dialog);
  await expect(dialog.getByRole("alert")).toBeVisible();
  await send(dialog);
  await expect(dialog.getByText("The results were not shared.")).toBeVisible();
  await expect(dialog.getByText("The result is too large to share.")).toBeVisible();
  await dialog.getByRole("button", { name: "Back to the form" }).click();
  await expect(dialog.getByLabel("Title")).toHaveValue("Late devices in November");
  await send(dialog);
  await expect.poll(() => keys().length).toBe(3);
  const [first, second, third] = keys();
  expect(first).toBeTruthy();
  expect(second).toBe(first);
  expect(third).not.toBe(first);
});

test("with result sharing off, the dialog says so and has no form", async ({ page }) => {
  const { dialog } = await openDialog(page, { [`GET ${SHARES}`]: { json: { items: [], sharing_enabled: false } } });
  await expect(dialog.getByText("Result sharing is off")).toBeVisible();
  await expect(dialog.getByLabel("Title")).toHaveCount(0);
});

test("the dialog fits every screen", async ({ page }) => {
  test.slow();
  const { dialog } = await openDialog(page);
  await fill(dialog);
  await fitsEverywhere(page, dialog, { modal: true });
});

async function openList(page: Page, which: "with" | "by", overrides: Overrides, query = "") {
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(`/w/acme/files/shared-${which}-me${query}`);
  await stubs.settled();
  return { stubs, results: page.getByRole("region", { name: "Results" }).last() };
}
const listed = (...items: unknown[]) => ({ json: { items, sharing_enabled: true } });

test("Shared with me lists the results that people share, with a link to their rows", async ({ page }) => {
  const { stubs, results } = await openList(page, "with", {
    [`GET ${SHARES}`]: listed(share("ready", { shared_by: MEERA, people: undefined })),
  });
  await expect(results.getByRole("row", { name: /Late devices in November/ })).toContainText("Meera Kapoor");
  await expect(results.getByRole("link", { name: "Late devices in November" })).toHaveAttribute(
    "href",
    "/w/acme/files/results/rsh_1",
  );
  await expect(results.getByRole("button")).toHaveCount(0);
  const asked = calls(stubs, "GET", SHARES).map((r) => new URL(r.url()).searchParams.get("direction"));
  expect(new Set(asked)).toEqual(new Set(["with_me"]));
});

test("Shared by me ends a share after asking; one that had already ended is no error", async ({ page }) => {
  const other = share("ready", { id: "rsh_2", title: "Orders by region" });
  const ended = { state: "ended", end_reason: "ended", ended_at: NOW };
  const { stubs, results } = await openList(page, "by", {
    [`GET ${SHARES}`]: [
      listed(share("ready"), other),
      listed(share("ready", ended), other),
      listed(share("ready", ended), { ...other, ...ended }),
    ],
    [`DELETE ${ONE}`]: { status: 204 },
    [`DELETE ${SHARES}/rsh_2`]: { status: 410, json: ERROR("KRISHIV_RESULT_SHARE_ENDED") },
  });
  const confirm = page.getByRole("dialog", { name: "End this share?" });
  await results.getByRole("button", { name: "End now: Late devices in November" }).click();
  await confirm.getByRole("button", { name: "Cancel" }).click();
  expect(calls(stubs, "DELETE", ONE)).toHaveLength(0);
  await results.getByRole("button", { name: "End now: Late devices in November" }).click();
  await confirm.getByRole("button", { name: "End now" }).click();
  await expect(results.getByRole("row", { name: /Late devices/ })).toContainText("Ended");
  await results.getByRole("button", { name: "End now: Orders by region" }).click();
  await confirm.getByRole("button", { name: "End now" }).click();
  await expect(results.getByRole("button")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("a share that could not be ended stays, with the reason", async ({ page }) => {
  const { results } = await openList(page, "by", {
    [`GET ${SHARES}`]: listed(share("ready")),
    [`DELETE ${ONE}`]: { status: 503, json: ERROR("KRISHIV_PLATFORM_UNAVAILABLE") },
  });
  await results.getByRole("button", { name: /^End now:/ }).click();
  await page.getByRole("dialog").getByRole("button", { name: "End now" }).click();
  await expect(page.getByRole("alert")).toContainText("The share was not ended:");
  await expect(results.getByRole("button", { name: /^End now:/ })).toBeVisible();
});

test("the list of results fits every screen", async ({ page }) => {
  test.slow();
  const { results } = await openList(page, "by", {
    [`GET ${SHARES}`]: listed(share("ready"), share("ended", { id: "rsh_2", end_reason: "expired" })),
  });
  await expect(results.getByRole("link")).toHaveCount(2);
  await fitsEverywhere(page, results);
});

async function openShare(page: Page, overrides: Overrides) {
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/files/results/rsh_1");
  await stubs.settled();
  return { stubs, grid: page.getByRole("region", { name: "Shared rows" }) };
}

test("a reader sees the rows, a page at a time", async ({ page }) => {
  const { stubs, grid } = await openShare(page, {
    [`GET ${ONE}`]: { json: share("ready", { row_count: 4 }) },
    [`GET ${ONE}/rows`]: [
      { json: { columns: COLUMNS, rows: ROWS, next_page_token: "2" } },
      { json: { columns: COLUMNS, rows: [["dev-09999", "us-east", "7"]] } },
    ],
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Late devices in November");
  await expect(grid.getByText("dev-04417")).toBeVisible();
  await expect(page.getByText("4 rows")).toBeVisible();
  await page.getByRole("button", { name: "Show more rows" }).click();
  await expect(grid.getByText("dev-09999")).toBeVisible();
  await expect(page.getByRole("button", { name: "Show more rows" })).toHaveCount(0);
  expect(calls(stubs, "GET", `${ONE}/rows`).map((r) => new URL(r.url()).searchParams.get("page"))).toEqual(["1", "2"]);
});

test("a share that ends while it is read takes its rows off the screen", async ({ page }) => {
  const { grid } = await openShare(page, {
    [`GET ${ONE}`]: { json: share("ready") },
    [`GET ${ONE}/rows`]: [
      { json: { columns: COLUMNS, rows: ROWS, next_page_token: "2" } },
      { status: 410, json: ERROR("KRISHIV_RESULT_SHARE_ENDED") },
    ],
  });
  await expect(grid.getByText("dev-04417")).toBeVisible();
  await page.getByRole("button", { name: "Show more rows" }).click();
  await expect(page.getByText("This share has ended")).toBeVisible();
  await expect(grid).toHaveCount(0);
  await expect(page.getByText("dev-04417")).toHaveCount(0);
});

test("a share that is not there, and one that only its details may be seen of", async ({ page }) => {
  const { stubs } = await openShare(page, {
    [`GET ${ONE}`]: [
      { status: 404, json: ERROR("KRISHIV_PLATFORM_NOT_FOUND") },
      { json: share("ready", { columns: undefined, shared_by: MEERA }) },
    ],
  });
  await expect(page.getByText("No such share")).toBeVisible();
  await page.reload();
  await expect(page.getByText("You can see that this share exists, but only the sharer")).toBeVisible();
  expect(calls(stubs, "GET", `${ONE}/rows`)).toHaveLength(0);
});

test("the rows of a share fit every screen", async ({ page }) => {
  test.slow();
  const { grid } = await openShare(page, {
    [`GET ${ONE}`]: { json: share("ready") },
    // One column: a wider table scrolls inside its own box, which the check would call off-screen.
    [`GET ${ONE}/rows`]: { json: { columns: COLUMNS.slice(0, 1), rows: ROWS.map((row) => row.slice(0, 1)) } },
  });
  await expect(grid.getByText("dev-04417")).toBeVisible();
  await fitsEverywhere(page, page.locator(".k-page"));
});

/** The setting's answer at a version. */
const at = (value: boolean, version: number) => ({
  json: { key: "results.sharing_enabled", value, version, set_at: NOW },
});
async function openSettings(page: Page, overrides: Overrides = {}) {
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto("/w/acme/settings");
  await stubs.settled();
  return { stubs, panel: page.getByRole("region", { name: "Result sharing" }) };
}

test("switching result sharing off asks first; switching it on does not", async ({ page }) => {
  const { stubs, panel } = await openSettings(page, {
    [`GET ${SETTING}`]: [at(true, 0), at(false, 1), at(true, 2)],
    [`PUT ${SETTING}`]: [at(false, 1), at(true, 2)],
  });
  await panel.getByRole("button", { name: "Switch off" }).click();
  const confirm = page.getByRole("dialog", { name: "Switch off result sharing?" });
  await expect(confirm).toContainText("Every result share in acme ends now.");
  expect(calls(stubs, "PUT", SETTING)).toHaveLength(0);
  await confirm.getByRole("button", { name: "Switch off" }).click();
  await panel.getByRole("button", { name: "Switch on" }).click();
  await expect(panel.getByRole("button", { name: "Switch off" })).toBeVisible();
  const puts = calls(stubs, "PUT", SETTING);
  expect(puts.map((r) => (r.postDataJSON() as { value: boolean }).value)).toEqual([false, true]);
  expect(puts.map((r) => r.headers()["if-match"])).toEqual(['"0"', '"1"']);
});

test("a setting that somebody else changed is shown again as it is now", async ({ page }) => {
  const { panel } = await openSettings(page, {
    [`GET ${SETTING}`]: [at(true, 0), at(false, 1)],
    [`PUT ${SETTING}`]: { status: 412, json: ERROR("KRISHIV_PLATFORM_PRECONDITION_FAILED") },
  });
  await panel.getByRole("button", { name: "Switch off" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Switch off" }).click();
  await expect(panel.getByRole("alert")).toContainText("Somebody else changed this setting.");
  await expect(panel.getByRole("button", { name: "Switch on" })).toBeVisible();
});

test("the result sharing panel fits every screen", async ({ page }) => {
  test.slow();
  const { panel } = await openSettings(page);
  await fitsEverywhere(page, panel);
});
