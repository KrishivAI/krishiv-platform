// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Approvals: the changes agents ask for as rows of Activity's requests; one proposal (`/w/{ws}/approvals/{id}`) with its
// whole payload; Approve and Reject with what each sends and how each answer is said; no Approve for a payload that is
// not shown whole, or past its time; the page and both dialogs at every screen size, light and dark.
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
const waits = (page: Page) =>
  page
    .getByRole("region", { name: "Waits for you" })
    .locator("li.k-item", { has: page.locator('a[href*="/approvals/"]') });
const row = (page: Page, id: string) => page.locator("li.k-item").filter({ has: page.locator(`a[href$="${id}"]`) });
const button = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true });

/** Presses the page's button, then the same one in its dialog. */
async function decide(page: Page, name: "Approve" | "Reject") {
  await button(page, name).click();
  await page.getByRole("dialog").getByRole("button", { name, exact: true }).click();
}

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

test("a proposal shows the whole payload, the operation before the agent's words", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("update_context_item");
  const shown = await page.getByRole("region", { name: "The arguments of update_context_item" }).textContent();
  expect(shown).toBe(JSON.stringify("arguments" in PAYLOAD ? PAYLOAD.arguments : undefined, null, 2));
  await expect(page.getByText("Say that orders are counted in euros")).toBeVisible();
});

test("Approve asks first, sends one decision, and says the change was made", async ({ page }) => {
  const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`);
  await button(page, "Approve").click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("update_context_item runs now, as you and with your rights.");
  await expect(dialog).toContainText("the agent sales-helper");
  expect(posts(stubs)).toEqual([]);
  await dialog.getByRole("button", { name: "Approve", exact: true }).click();
  await expect(page.getByRole("status").getByText("Approved, and the change was made.")).toBeVisible();
  await expect(button(page, "Approve")).toHaveCount(0);
  await expect(page.locator("dd").getByText("you", { exact: true })).toBeVisible();
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:accept`]);
  expect(posts(stubs)[0]?.request.headers()["idempotency-key"]).toBeTruthy();
});

test("an approval whose change is refused says so, with the error", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`, {
    [`POST ${ONE}:accept`]: { json: { ...waiting, state: "failed", error_class: "KRISHIV_VERSION_MISMATCH" } },
  });
  await decide(page, "Approve");
  await expect(page.getByRole("status").getByText("refused and not made (KRISHIV_VERSION_MISMATCH)")).toBeVisible();
});

for (const [state, words] of [
  ["applied", "Approved, and the change was made."],
  ["failed", "refused and not made (KRISHIV_VERSION_MISMATCH)"],
  ["expired", "it expired before the change was made"],
] as const)
  test(`an approval still under way is said again when it ends as ${state}`, async ({ page }) => {
    let now: object = waiting;
    await open(page, `${LIST}/${WAITING_UPDATE}`, {
      [`POST ${ONE}:accept`]: { json: { ...waiting, state: "approved" } },
    });
    await page.route(`**${ONE}`, (route) => route.fulfill({ json: { ...now, payload: PAYLOAD } }));
    now = { ...waiting, state: "applying" };
    await decide(page, "Approve");
    const said = page.getByRole("status");
    await expect(said.getByText("Approved. The change is being made.")).toBeVisible();
    now = { ...waiting, state, error_class: state === "failed" ? "KRISHIV_VERSION_MISMATCH" : null };
    await nextPoll(page);
    await expect(said.getByText(words)).toBeVisible();
    await expect(said.getByText("being made")).toHaveCount(0);
  });

test("Reject sends one decision and says the change will not be made", async ({ page }) => {
  const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`, MAY_DECIDE);
  await decide(page, "Reject");
  await expect(page.getByText("Rejected. The change will not be made.")).toBeVisible();
  await expect(button(page, "Reject")).toHaveCount(0);
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
  await page.getByRole("main").getByRole("link", { name: "Requests" }).click();
  await expect(waits(page)).toHaveCount(1);
});

for (const [status, words] of [
  [409, "in the meantime"],
  [403, "You cannot decide on this proposal."],
  [503, "It may or may not have gone through"],
] as const)
  test(`a ${status} to a decision is said, and the proposal read again`, async ({ page }) => {
    const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`, {
      [`POST ${ONE}:accept`]: { status, json: ERROR("KRISHIV_X") },
    });
    const reads = () => stubs.sent.filter((s) => s.method === "GET" && s.path === ONE).length;
    const before = reads();
    await decide(page, "Approve");
    await expect(page.getByRole("alert")).toContainText(words);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    expect(reads()).toBeGreaterThan(before);
    expect(posts(stubs)).toHaveLength(1);
  });

test("a payload kept elsewhere, or with a number a browser rounds, can be rejected but not approved", async ({
  page,
}) => {
  for (const payload of [
    { held: "storage", object: "proposals/x", bytes: 90_000, sha256: "00" },
    { held: "here", arguments: { limit: 2 ** 60 } },
  ]) {
    await page.unrouteAll();
    await open(page, `${LIST}/${WAITING_UPDATE}`, { [`GET ${ONE}`]: { json: { ...waiting, payload } } });
    await expect(page.getByText("it cannot be approved here")).toBeVisible();
    await expect(button(page, "Reject")).toBeVisible();
    await expect(button(page, "Approve")).toHaveCount(0);
  }
});

test("an open dialog closes when the page moves to another proposal, and stays closed on the way back", async ({
  page,
}) => {
  const stubs = await open(page, REQUESTS, MAY_DECIDE);
  const to = async (id: string, by: () => Promise<unknown>) => {
    await by();
    await page.waitForURL(`**${LIST}/${id}`);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(
      id === WAITING_UPDATE ? "update_context_item" : "delete_context_item",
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

  for (const name of ["Approve", "Reject"]) {
    await button(page, name).click();
    await expect(page.getByRole("dialog")).toBeVisible();
    await to(WAITING_DELETE, () => page.goBack());
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await to(WAITING_UPDATE, () => page.goForward());
    await expect(page.getByRole("dialog")).toHaveCount(0);
  }
  expect(posts(stubs)).toEqual([]);
  await decide(page, "Reject");
  await expect(page.getByText("Rejected. The change will not be made.")).toBeVisible();
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
});

test("a decided and an expired proposal offer no decision", async ({ page }) => {
  await open(page, `${LIST}/${FAILED}`);
  await expect(page.getByText("KRISHIV_VERSION_MISMATCH")).toBeVisible();
  for (const id of [FAILED, APPLIED, LATE]) {
    await page.goto(`${LIST}/${id}`);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("update_context_item");
    await expect(button(page, "Approve")).toHaveCount(0);
    await expect(button(page, "Reject")).toHaveCount(0);
  }
});

test("time running out on the open page takes the decision away, also in its open dialog", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_DELETE}`);
  await button(page, "Approve").click();
  for (let i = 0; i < 3; i++) await nextPoll(page);
  await expect(page.getByRole("dialog").getByRole("button", { name: "Approve", exact: true })).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(button(page, "Approve")).toHaveCount(0);
});

test("one that is not there, or not this person's to see, is not found", async ({ page }) => {
  await open(page, `${LIST}/${WAITING_UPDATE}`, { [`GET ${ONE}`]: { status: 404, json: ERROR("KRISHIV_NOT_FOUND") } });
  await expect(page.getByText("Proposal not found")).toBeVisible();
});

test("the page fits every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, `${LIST}/${WAITING_UPDATE}`);
  await fitsEverywhere(page, page.getByRole("main"));
});

for (const name of ["Approve", "Reject"])
  test(`the ${name} dialog fits every screen, light and dark`, async ({ page }) => {
    test.setTimeout(120_000);
    await open(page, `${LIST}/${WAITING_UPDATE}`);
    await button(page, name).click();
    await expect(page.getByRole("dialog").getByRole("region")).toBeVisible();
    await fitsEverywhere(page, page.getByRole("dialog"), { modal: true });
  });
