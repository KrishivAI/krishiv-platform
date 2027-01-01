// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Approvals: the changes agents ask for as rows of Activity's requests; one proposal (`/w/{ws}/approvals/{id}`) with its
// whole payload; Approve and Decline with what each sends and how each answer is said; no Approve for a payload that is
// not shown whole, or past its time; the page and its window at every screen size, light and dark.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { CAPABILITIES, nextPoll, runningClock, stubApi, type Overrides } from "./stubs";
import { APPLIED, FAILED, LATE, PAYLOAD, PROPOSALS, WAITING_DELETE, WAITING_UPDATE } from "./stubs-proposals";
import { fitsEverywhere } from "./widths";

const W = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const LIST = "/w/acme/approvals";
const ONE = `${W}/proposals/${WAITING_UPDATE}`;
const waiting = PROPOSALS[0];

async function open(page: Page, path: string, overrides: Overrides = {}) {
  await runningClock(page);
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
const posts = (stubs: Awaited<ReturnType<typeof open>>) => stubs.sent.filter((s) => s.method === "POST");
const REQUESTS = "/w/acme/access?tab=requests";
const MAY_DECIDE: Overrides = {
  [`GET ${W}/me/capabilities`]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "approvals"] } },
};
const rows = (page: Page) => page.locator("li.k-item").filter({ has: page.locator('a[href*="/approvals/"]') });
const waits = (page: Page) => rows(page).filter({ hasText: "Waits for you" });
const row = (page: Page, id: string) => page.locator("li.k-item").filter({ has: page.locator(`a[href$="${id}"]`) });
const button = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true });

const exact = (page: Page) => page.getByRole("region", { name: "The exact change" });
const title = (page: Page) => page.getByRole("heading", { level: 1 });

/** Presses Approve, then the same in its window. */
async function approve(page: Page) {
  await button(page, "Approve").click();
  await page.getByRole("dialog").getByRole("button", { name: "Approve", exact: true }).click();
}
/** Nothing to confirm: the change only does not run, and the agent can ask again. */
const decline = (page: Page) => button(page, "Decline").click();

test("what agents ask to change is among the requests: what waits, and how the others ended", async ({ page }) => {
  await open(page, "/w/acme", MAY_DECIDE);
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).click();
  await page.getByRole("navigation", { name: "Activity" }).getByRole("link", { name: "Requests" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/access\?tab=requests$/);
  await expect(rows(page)).toHaveCount(6);
  await expect(waits(page)).toHaveCount(2);
  await expect(row(page, WAITING_UPDATE)).toContainText("sales-helper");
  for (const [id, word] of [
    [LATE, "Expired"],
    [APPLIED, "Done"],
    [FAILED, "Failed"],
  ] as const)
    await expect(row(page, id)).toContainText(word);
  await row(page, WAITING_UPDATE).getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`${LIST}/${WAITING_UPDATE}$`));
});

test("the address the list had before leads to the requests", async ({ page }) => {
  await open(page, LIST, MAY_DECIDE);
  await expect(page).toHaveURL(/\/w\/acme\/access\?tab=requests$/);
  await expect(waits(page)).toHaveCount(2);
});

test("without the right to decide, what agents ask for is not read", async ({ page }) => {
  const stubs = await open(page, REQUESTS);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Activity");
  await expect(rows(page)).toHaveCount(0);
  expect(stubs.sent.filter((s) => s.path.endsWith("/proposals"))).toEqual([]);
});

test("a proposal that expires while the page is open waits no longer", async ({ page }) => {
  await open(page, REQUESTS, MAY_DECIDE);
  await expect(waits(page)).toHaveCount(2);
  for (let i = 0; i < 3; i++) await nextPoll(page);
  await expect(waits(page)).toHaveCount(1);
  await expect(row(page, WAITING_DELETE)).toContainText("Expired");
});

test("an empty page of the answer is read past, and only so far", async ({ page }) => {
  // The menu's count reads the first page too: a page is told by its token.
  let read = 0;
  await runningClock(page);
  await stubApi(page, MAY_DECIDE);
  await page.route(`**${W}/proposals?*`, (route) => {
    const at = Number(new URL(route.request().url()).searchParams.get("page_token")?.slice(1) ?? 0) + 1;
    read = Math.max(read, at);
    return route.fulfill({
      json: { items: at === 6 ? [waiting] : [], next_page_token: at === 6 ? null : `t${at}` },
    });
  });
  await page.goto(REQUESTS);
  await expect(page.getByText("Nothing read so far fits.")).toBeVisible();
  await expect.poll(() => read).toBe(5);
  await page.getByRole("button", { name: "Show more" }).click();
  await expect(rows(page)).toHaveCount(1);
});

test("a proposal shows the exact change before the agent's words, and until when to answer", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`);
  await expect(title(page)).toHaveText("Update context item");
  expect(await exact(page).textContent()).toBe(
    JSON.stringify("arguments" in PAYLOAD ? PAYLOAD.arguments : undefined, null, 2),
  );
  await expect(page.getByRole("heading", { level: 2 })).toHaveText(["The exact change", "Who asks"]);
  await expect(page.getByText("Say that orders are counted in euros")).toBeVisible();
  await expect(page.getByText("Answer before")).toBeVisible();
  await page.getByText("Details for support").click();
  await expect(page.getByText("Operation: update_context_item")).toBeVisible();
});

test("Approve asks first, sends one answer, and says the change was made", async ({ page }) => {
  const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`);
  await button(page, "Approve").click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("It runs now, once, as you and with your rights.");
  await expect(dialog).toContainText("names you and sales-helper");
  expect(posts(stubs)).toEqual([]);
  await dialog.getByRole("button", { name: "Approve", exact: true }).click();
  const said = page.getByRole("status");
  await expect(said.getByRole("heading", { name: "The change was made" })).toBeVisible();
  await expect(said.getByText("You approved it.")).toBeVisible();
  await expect(button(page, "Approve")).toHaveCount(0);
  await expect(page.getByText("Answer before")).toHaveCount(0);
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:accept`]);
  expect(posts(stubs)[0]?.request.headers()["idempotency-key"]).toBeTruthy();
});

test("an approval whose change is refused says so, with the error for support", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`, {
    [`POST ${ONE}:accept`]: {
      json: {
        ...waiting,
        state: "failed",
        error_class: "KRISHIV_VERSION_MISMATCH",
        decided_by: { kind: "person", id: "m-1" },
      },
    },
  });
  await approve(page);
  const said = page.getByRole("status");
  await expect(said.getByText("You approved it, but it was refused. The agent has to ask again.")).toBeVisible();
  await said.getByText("Details for support").click();
  await expect(said.getByText("Error: KRISHIV_VERSION_MISMATCH")).toBeVisible();
});

for (const [state, words] of [
  ["applied", "The change was made"],
  ["failed", "but it was refused"],
  ["expired", "but its time ran out first"],
] as const)
  test(`an approval still under way is said again when it ends as ${state}`, async ({ page }) => {
    const decided_by = { kind: "person", id: "m-1" };
    let now: object = waiting;
    await open(page, `${LIST}/${WAITING_UPDATE}`, {
      [`POST ${ONE}:accept`]: { json: { ...waiting, state: "approved", decided_by } },
    });
    await page.route(`**${ONE}`, (route) => route.fulfill({ json: { ...now, payload: PAYLOAD } }));
    now = { ...waiting, state: "applying", decided_by };
    await approve(page);
    const said = page.getByRole("status");
    await expect(said.getByText("The change is being made")).toBeVisible();
    now = { ...waiting, state, decided_by, error_class: state === "failed" ? "KRISHIV_VERSION_MISMATCH" : null };
    await nextPoll(page);
    await expect(said.getByText(words)).toBeVisible();
    await expect(said.getByText("being made")).toHaveCount(0);
  });

test("Decline sends one answer at once and says the change will not be made", async ({ page }) => {
  const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`, MAY_DECIDE);
  await button(page, "Decline").dblclick();
  await expect(page.getByRole("heading", { name: "The change will not be made" })).toBeVisible();
  await expect(page.getByText("You declined it.")).toBeVisible();
  await expect(button(page, "Decline")).toHaveCount(0);
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
  await page.getByRole("main").getByRole("link", { name: "Requests" }).click();
  await expect(waits(page)).toHaveCount(1);
  await expect(row(page, WAITING_UPDATE)).toContainText("Declined");
});

for (const [status, words] of [
  [409, "Your answer came too late"],
  [403, "You cannot answer this request"],
  [503, "It is not known whether your answer went through"],
] as const)
  test(`a ${status} to an answer is said, and the proposal read again`, async ({ page }) => {
    const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`, {
      [`POST ${ONE}:accept`]: { status, json: ERROR("KRISHIV_X") },
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path === ONE).length;
    const before = reads();
    await approve(page);
    await expect(page.getByRole("alert")).toContainText(words);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    expect(reads()).toBeGreaterThan(before);
    expect(posts(stubs)).toHaveLength(1);
  });

test("a payload kept elsewhere, or with a number a browser rounds, can be declined but not approved", async ({
  page,
}) => {
  for (const payload of [
    { held: "storage", object: "proposals/x", bytes: 90_000, sha256: "00" },
    { held: "here", arguments: { limit: 2 ** 60 } },
  ]) {
    await page.unrouteAll();
    await open(page, `${LIST}/${WAITING_UPDATE}`, { [`GET ${ONE}`]: { json: { ...waiting, payload } } });
    await expect(page.getByText("So it cannot be approved here. You can decline it.")).toBeVisible();
    await expect(exact(page)).toHaveCount(0);
    await expect(button(page, "Decline")).toBeVisible();
    await expect(button(page, "Approve")).toHaveCount(0);
  }
});

test("an open window closes when the page moves to another proposal, and stays closed on the way back", async ({
  page,
}) => {
  const stubs = await open(page, REQUESTS, MAY_DECIDE);
  const to = async (id: string, by: () => Promise<unknown>) => {
    await by();
    await page.waitForURL(`**${LIST}/${id}`);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(
      id === WAITING_UPDATE ? "Update context item" : "Delete context item",
    );
  };
  // From one proposal straight to the other, in the same page: the case that Back and Forward make.
  await to(WAITING_UPDATE, () => row(page, WAITING_UPDATE).getByRole("link").click());
  await page.goBack();
  await to(WAITING_DELETE, () => row(page, WAITING_DELETE).getByRole("link").click());
  await page.evaluate((href) => {
    const link = Object.assign(document.createElement("a"), { href });
    document.body.append(link);
    link.click();
    link.remove();
  }, `${LIST}/${WAITING_UPDATE}`);
  await to(WAITING_UPDATE, () => Promise.resolve());

  await button(page, "Approve").click();
  await expect(page.getByRole("dialog")).toBeVisible();
  await to(WAITING_DELETE, () => page.goBack());
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await to(WAITING_UPDATE, () => page.goForward());
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(posts(stubs)).toEqual([]);
  // Nor does the answer to one proposal stand on the other.
  await decline(page);
  await expect(page.getByText("You declined it.")).toBeVisible();
  await to(WAITING_DELETE, () => page.goBack());
  await expect(page.getByText("You declined it.")).toHaveCount(0);
  await expect(button(page, "Decline")).toBeEnabled();
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
});

test("a decided and an expired proposal say how they ended, and offer no answer", async ({ page }) => {
  await open(page, `${LIST}/${FAILED}`);
  for (const [id, words] of [
    [FAILED, "Somebody approved it, but it was refused."],
    [APPLIED, "You approved it."],
    [LATE, "Nobody answered in time."],
  ] as const) {
    await page.goto(`${LIST}/${id}`);
    await expect(title(page)).toHaveText("Update context item");
    await expect(page.getByRole("status")).toContainText(words);
    await expect(button(page, "Approve")).toHaveCount(0);
    await expect(button(page, "Decline")).toHaveCount(0);
  }
});

test("time running out on the open page takes the answer away, also in its open window", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_DELETE}`);
  await button(page, "Approve").click();
  for (let i = 0; i < 3; i++) await nextPoll(page);
  await expect(page.getByRole("dialog").getByRole("button", { name: "Approve", exact: true })).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(button(page, "Approve")).toHaveCount(0);
});

test("one that is not there, or not this person's to see, is not found", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`, { [`GET ${ONE}`]: { status: 404, json: ERROR("KRISHIV_NOT_FOUND") } });
  await expect(page.getByText("Request not found")).toBeVisible();
});

test("the page fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, `${LIST}/${WAITING_UPDATE}`);
  await fitsEverywhere(page, page.getByRole("main"));
});

test("the Approve window fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, `${LIST}/${WAITING_UPDATE}`);
  await button(page, "Approve").click();
  await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
});

test("how a refused change ended fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, `${LIST}/${FAILED}`);
  await expect(page.getByRole("status")).toContainText("refused");
  await fitsEverywhere(page, page.getByRole("main"));
});
