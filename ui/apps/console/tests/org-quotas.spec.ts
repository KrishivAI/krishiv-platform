// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's quotas: a limit saved with If-Match, no limit as an empty field, what is refused at the field, a
// 412 that says what someone else set, and a plan that sets the quotas itself.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import { nextPoll, NOW, QUOTAS, runningClock, stubApi, type Overrides } from "./stubs";

const API = "/api/v1/org/quotas";

async function open(page: Page, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/quotas");
  await stubs.settled();
  return stubs;
}

const puts = (stubs: Awaited<ReturnType<typeof open>>) =>
  stubs.sent.filter((s) => s.method === "PUT" && s.path === API);
const field = (page: Page) => page.getByRole("textbox", { name: "vCPUs running at once" });
const save = (page: Page) => page.getByRole("button", { name: "Save changes" });
const saved = (page: Page) => page.getByRole("status").filter({ hasText: "Saved." });

test("a limit is saved with the version read, and the result takes the focus", async ({ page }) => {
  const stubs = await open(page);
  await expect(field(page)).toHaveValue("64");
  await expect(save(page)).toHaveCount(0);
  await field(page).fill(" 128 ");
  await expect(page.getByText("Unsaved changes")).toBeVisible();
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  await expect(field(page)).toHaveValue("128");
  await expect(save(page)).toHaveCount(0);
  expect(puts(stubs).map((p) => p.request.postDataJSON())).toEqual([{ compute_vcpus: 128 }]);
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe(`"${QUOTAS.version}"`);
});

test("an empty field takes the limit away, and 0 is a limit", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("");
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  await expect(field(page)).toHaveValue("");
  await expect(field(page)).toHaveAttribute("placeholder", "No limit");
  await field(page).fill("0");
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  await expect(field(page)).toHaveValue("0");
  expect(puts(stubs).map((p) => p.request.postDataJSON())).toEqual([{ compute_vcpus: null }, { compute_vcpus: 0 }]);
});

test("an organization without quotas has no limit, and its first one is saved over version 0", async ({ page }) => {
  const stubs = await open(page, { [`GET ${API}`]: { json: { compute_vcpus: null, version: 0 } } });
  await expect(field(page)).toHaveValue("");
  await field(page).fill("16");
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe('"0"');
});

test("Discard brings back the limit served", async ({ page }) => {
  const stubs = await open(page);
  await field(page).fill("8");
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(field(page)).toHaveValue("64");
  await expect(field(page)).toBeFocused();
  await expect(save(page)).toHaveCount(0);
  expect(puts(stubs)).toHaveLength(0);
});

test("what is not a whole number is refused at the field, and nothing is sent", async ({ page }) => {
  const stubs = await open(page);
  for (const text of ["-1", "1.5", "many"]) {
    await field(page).fill(text);
    await save(page).click();
    await expect(field(page)).toBeFocused();
    await expect(field(page)).toHaveAccessibleDescription(/^Enter a whole number, 0 or more/);
  }
  expect(puts(stubs)).toHaveLength(0);
});

for (const { theirs, says } of [
  { theirs: 32, says: /^Someone else changed this to 32 / },
  { theirs: null, says: /^Someone else removed the limit / },
])
  test(`a save over someone else's ${theirs ?? "removal"} says so; the next one replaces it`, async ({ page }) => {
    const key = `PUT ${API}`;
    const overrides: Overrides = { [key]: { status: 412, json: ERROR("precondition_failed") } };
    const stubs = await open(page, overrides);
    overrides[`GET ${API}`] = { json: { compute_vcpus: theirs, version: 5 } };
    await field(page).fill("128");
    await save(page).click();
    await expect(field(page)).toHaveAccessibleDescription(says);
    await expect(field(page)).toBeFocused();
    await expect(field(page)).toHaveValue("128");
    delete overrides[key];
    await save(page).click();
    await expect(saved(page)).toBeFocused();
    expect(await puts(stubs)[1]?.request.headerValue("If-Match")).toBe('"5"');
  });

test("a save refused because someone else set the same limit is saved all the same", async ({ page }) => {
  const overrides: Overrides = { [`PUT ${API}`]: { status: 412, json: ERROR("precondition_failed") } };
  const stubs = await open(page, overrides);
  overrides[`GET ${API}`] = { json: { compute_vcpus: 128, version: 5 } };
  await field(page).fill("128");
  await save(page).click();
  await expect(saved(page)).toBeFocused();
  await expect(field(page)).toHaveValue("128");
  await expect(save(page)).toHaveCount(0);
  expect(puts(stubs)).toHaveLength(1);
});

test("someone else's change read while typing leaves what was typed, and the save names the version typed over", async ({
  page,
}) => {
  await runningClock(page);
  const overrides: Overrides = {};
  const stubs = await stubApi(page, overrides);
  await page.goto("/org/quotas");
  await stubs.settled();
  await field(page).fill("32");
  await expect(save(page)).toBeEnabled();
  overrides[`GET ${API}`] = { json: { compute_vcpus: 32, version: 5 } };
  await nextPoll(page);
  await expect(save(page)).toHaveCount(0); // their 32 was read: what is typed is no change any more
  await expect(field(page)).toHaveValue("32");
  await field(page).fill("128");
  await save(page).click();
  await expect.poll(() => puts(stubs).length).toBe(1);
  expect(await puts(stubs)[0]?.request.headerValue("If-Match")).toBe(`"${QUOTAS.version}"`);
});

test("a limit the server refuses is said at the field", async ({ page }) => {
  await open(page, { [`PUT ${API}`]: { status: 400, json: ERROR("invalid_argument") } });
  await field(page).fill("4000000000");
  await save(page).click();
  await expect(field(page)).toBeFocused();
  await expect(field(page)).toHaveAccessibleDescription(/^refused/);
  await expect(field(page)).toHaveValue("4000000000");
});

test("where the plan sets the quotas, the refusal says so and keeps what was typed", async ({ page }) => {
  await open(page, { [`PUT ${API}`]: { status: 403, json: ERROR("permission_denied") } });
  await field(page).fill("128");
  await save(page).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Not saved. Either your plan sets the quotas, or you are not an organization admin.",
  );
  await expect(field(page)).toBeFocused();
  await expect(field(page)).toHaveValue("128");
});

test("a save that fails keeps what was typed and says why", async ({ page }) => {
  await open(page, { [`PUT ${API}`]: { status: 500, json: ERROR("internal") } });
  await field(page).fill("128");
  await save(page).click();
  await expect(page.getByRole("alert")).toHaveText("Not saved: refused");
  await expect(field(page)).toBeFocused();
  await expect(save(page)).toBeEnabled();
});
