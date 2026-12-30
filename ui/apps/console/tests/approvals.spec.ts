// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Approvals (`/w/{ws}/approvals`): the three lists, and older pages read while a list is empty; one proposal with its
// whole payload; Approve and Reject with what each sends and how each answer is said; no Approve for a payload that is
// not shown whole, or past its time; both pages and both dialogs at every screen size, light and dark.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { NOT_LOADED, refuseChunkWith } from "./chunks";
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
const rows = (page: Page, list: string) => page.getByRole("region", { name: list }).locator("tbody tr");
const button = (page: Page, name: string) => page.getByRole("main").getByRole("button", { name, exact: true });

/** Presses the page's button, then the same one in its dialog. */
async function decide(page: Page, name: "Approve" | "Reject") {
  await button(page, name).click();
  await page.getByRole("dialog").getByRole("button", { name, exact: true }).click();
}

test("the menu leads to what waits, and the lists hold what was decided and what expired", async ({ page }) => {
  await open(page, "/w/acme", {
    [`GET ${W}/me/capabilities`]: { json: { ...CAPABILITIES, pages: [...CAPABILITIES.pages, "approvals"] } },
  });
  // The requests are a tab of Activity, apart from Settings: whoever manages one object answers here too.
  await page.getByRole("navigation", { name: "Workspace" }).getByRole("link", { name: "Activity" }).click();
  await page.getByRole("navigation", { name: "Activity" }).getByRole("link", { name: "Requests" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Requests");
  await expect(page).toHaveURL(/\/w\/acme\/access\?tab=requests$/);
  // The second tab of the same entry: what agents proposed, with how many wait.
  await page
    .getByRole("navigation", { name: "Requests" })
    .getByRole("link", { name: /^Requests/ })
    .click();
  await expect(page).toHaveURL(/\/w\/acme\/approvals$/);
  await expect(rows(page, "Waiting")).toHaveCount(2);
  const first = rows(page, "Waiting").first();
  await expect(first).toContainText("update_context_item");
  await expect(first).toContainText("The agent says: Say that orders are counted in euros");
  await expect(first).toContainText("sales-helper");
  await expect(first.getByRole("button")).toHaveText(["Reject", "Approve"]);

  await button(page, "Decided").click();
  await expect(rows(page, "Decided")).toHaveCount(3);
  await expect(rows(page, "Decided").getByRole("button")).toHaveCount(0);
  await expect(rows(page, "Decided").nth(1)).toContainText("Failed");
  await button(page, "Expired").click();
  await expect(rows(page, "Expired")).toHaveCount(1);
  await expect(rows(page, "Expired").getByRole("link")).toHaveAttribute("href", new RegExp(LATE));
});

test("the dialog's code does not load: the list is there to read, and nothing can be decided before a reload", async ({
  page,
}) => {
  const chunks = await refuseChunkWith(page, "ap-payload");
  await open(page, LIST);
  await expect(page.getByRole("heading", NOT_LOADED)).toBeVisible();
  expect(chunks.refused).toBeGreaterThan(0);
  await expect(rows(page, "Waiting")).toHaveCount(2);
  const buttons = rows(page, "Waiting").getByRole("button");
  await expect(buttons).toHaveCount(4);
  for (const b of await buttons.all()) await expect(b).toBeDisabled();
  chunks.failing = false;
  await page.getByRole("button", { name: "Reload", exact: true }).click();
  await expect(buttons.first()).toBeEnabled();
  await expect(page.getByRole("heading", NOT_LOADED)).toHaveCount(0);
});

test("the list stays in the address: a reload and Back from a proposal open the same one", async ({ page }) => {
  await open(page, LIST);
  await expect(page.getByRole("columnheader", { name: "State" })).toHaveCount(0);
  await button(page, "Decided").click();
  await expect(page).toHaveURL(/approvals\?list=decided$/);
  await expect(page.getByRole("columnheader", { name: "State" })).toBeVisible();
  await page.reload();
  await expect(rows(page, "Decided")).toHaveCount(3);
  await rows(page, "Decided").first().getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`${LIST}/[^/?]+$`));
  await page.goBack();
  await expect(rows(page, "Decided")).toHaveCount(3);
  await button(page, "Waiting").click();
  await expect(page).toHaveURL(new RegExp(`${LIST}$`));
  await page.goto(`${LIST}?list=unknown`);
  await expect(rows(page, "Waiting")).toHaveCount(2);
});

test("Approve in a row shows the exact arguments first, and the answer names the operation", async ({ page }) => {
  const stubs = await open(page, LIST);
  await button(page, "Approve update_context_item").click();
  const dialog = page.getByRole("dialog");
  const shown = dialog.getByRole("region", { name: "The arguments of update_context_item" });
  await expect(shown).toHaveText(JSON.stringify("arguments" in PAYLOAD ? PAYLOAD.arguments : undefined, null, 2));
  await expect(dialog).toContainText("as you and with your rights");
  expect(posts(stubs)).toEqual([]);
  await dialog.getByRole("button", { name: "Approve", exact: true }).click();
  await expect(page.getByRole("status").getByText("Approved, and the change was made.")).toContainText(
    "update_context_item",
  );
  await expect(rows(page, "Waiting")).toHaveCount(1);
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:accept`]);
});

test("a row's Approve stays off while the arguments are loading, unread or not exact; Reject does not", async ({
  page,
}) => {
  const inDialog = (name: string) => page.getByRole("dialog").getByRole("button", { name, exact: true });
  const payload = { held: "here", arguments: { limit: 2 ** 60 } };
  const stubs = await open(page, LIST, { [`GET ${ONE}`]: { json: { ...waiting, payload } } });
  await button(page, "Approve update_context_item").click();
  await expect(page.getByRole("dialog")).toContainText("it cannot be approved here");
  await expect(inDialog("Approve")).toBeDisabled();
  await page.keyboard.press("Escape");

  let answer = () => {};
  const held = new Promise<void>((done) => (answer = done));
  await page.route(`**${W}/proposals/${WAITING_DELETE}`, async (route) => {
    await held;
    await route.fulfill({ status: 503, json: ERROR("KRISHIV_X") });
  });
  await button(page, "Approve delete_context_item").click();
  await expect(inDialog("Approve")).toBeDisabled();
  answer();
  await expect(inDialog("Approve")).toBeDisabled();
  await page.keyboard.press("Escape");
  expect(posts(stubs)).toEqual([]);

  await button(page, "Reject update_context_item").click();
  await inDialog("Reject").click();
  await expect(page.getByRole("status")).toContainText("Rejected. The change will not be made.");
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
});

test("a proposal that expires while the page is open leaves the waiting list", async ({ page }) => {
  await open(page, LIST);
  await expect(rows(page, "Waiting")).toHaveCount(2);
  await nextPoll(page);
  await nextPoll(page);
  await nextPoll(page);
  await expect(rows(page, "Waiting")).toHaveCount(1);
});

test("an empty page of the answer is read past, and only so far", async ({ page }) => {
  let read = 0;
  await runningClock(page);
  await stubApi(page);
  await page.route(`**${W}/proposals?*`, (route) => {
    read += 1;
    return route.fulfill({
      json: { items: read === 7 ? [waiting] : [], next_page_token: read === 7 ? null : `t${read}` },
    });
  });
  await page.goto(LIST);
  await expect(page.getByText("None among the newest proposals")).toBeVisible();
  expect(read).toBe(5);
  await button(page, "Read older proposals").click();
  await expect.poll(() => read).toBe(6);
  await button(page, "Read older proposals").click();
  await expect(rows(page, "Waiting")).toHaveCount(1);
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
  const stubs = await open(page, `${LIST}/${WAITING_UPDATE}`);
  await decide(page, "Reject");
  await expect(page.getByText("Rejected. The change will not be made.")).toBeVisible();
  await expect(button(page, "Reject")).toHaveCount(0);
  expect(posts(stubs).map((s) => s.path)).toEqual([`${ONE}:reject`]);
  await page.getByRole("main").getByRole("link", { name: "Requests" }).click();
  await expect(rows(page, "Waiting")).toHaveCount(1);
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
  const stubs = await open(page, LIST);
  const to = async (id: string, by: () => Promise<unknown>) => {
    await by();
    await page.waitForURL(`**${LIST}/${id}`);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText(
      id === WAITING_UPDATE ? "update_context_item" : "delete_context_item",
    );
  };
  // From one proposal straight to the other, in the same page: the case that Back and Forward make.
  const row = (id: string) => rows(page, "Waiting").locator(`a[href$="${id}"]`);
  await to(WAITING_UPDATE, () => row(WAITING_UPDATE).click());
  await page.goBack();
  await to(WAITING_DELETE, () => row(WAITING_DELETE).click());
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

test("both pages fit every screen, light and dark", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page, LIST);
  await fitsEverywhere(page, page.getByRole("main"));
  await page.goto(`${LIST}/${WAITING_UPDATE}`);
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
