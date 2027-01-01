// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One member of a workspace: their role and account; whether they can reach an object, with the question in the
// address and asked again after access is given; what they did, read only when Activity is opened; their groups, for
// an organization admin only; removing them; "not found" for a principal that is not a member and for a caller who is
// not a workspace admin.
import { expect, test, type Page } from "@playwright/test";
import { ERROR } from "./auth-helpers";
import {
  AUDIT_OVERRIDES,
  CAPABILITIES,
  GRANTS,
  ME,
  NOW,
  stubApi,
  THROUGH_TEAM,
  WS_MEMBERS,
  type Overrides,
} from "./stubs";
import { AUDIT_FIRST } from "./stubs-audit";
import { fitsEverywhere } from "./widths";

const WS = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a";
const OBJECT = "table/main.ops.readings";
const id = (name: string) => WS_MEMBERS.items.find((x) => x.name === name)?.id ?? "";
const EXPLAIN = `POST ${WS}/access:explain`;

async function open(page: Page, who: string, query = "", overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, { ...AUDIT_OVERRIDES, ...overrides });
  await page.goto(`/w/acme/access/${who}${query}`);
  await stubs.settled();
  return stubs;
}
const sentTo = (stubs: Awaited<ReturnType<typeof open>>, method: string, path: string) =>
  stubs.sent.filter((s) => s.method === method && s.path === path);
const tabs = (page: Page, name: string) => page.getByRole("navigation", { name: `Views of ${name}` });

test("a member's name in the list opens their page: role, address, account, and the way back", async ({ page }) => {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, AUDIT_OVERRIDES);
  await page.goto("/w/acme/access");
  await stubs.settled();
  await page.getByRole("link", { name: "Asha Rao" }).click();
  await expect(page).toHaveURL(new RegExp(`/w/acme/access/${id("Asha Rao")}$`));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Asha Rao");
  const main = page.getByRole("main");
  for (const fact of ["Role here", "asha@example.com", "Sep 1, 2026", "Active", "Last sign-in"])
    await expect(main).toContainText(fact);
  await expect(tabs(page, "Asha Rao").getByRole("link")).toHaveCount(3);
  await fitsEverywhere(page, main);
  await main.getByRole("link", { name: "Access" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/access$/);
});

test("a link with an object and a verb opens with the answer, and a new question goes to the address", async ({
  page,
}) => {
  const stubs = await open(page, id("Meera Kapoor"), `?object=${OBJECT}&verb=WRITE`, {
    [EXPLAIN]: { json: { allowed: true, chain: [] } },
    [`GET ${WS}/grants`]: { json: GRANTS },
  });
  await expect(page.getByText("Meera Kapoor can write table main.ops.readings.")).toBeVisible();
  expect(sentTo(stubs, "POST", `${WS}/access:explain`)).toHaveLength(1);
  await page.getByRole("textbox", { name: "On" }).fill("table/main.ops.other");
  await page.getByRole("button", { name: "Check" }).click();
  await expect(page).toHaveURL(/object=table(\/|%2F)main\.ops\.other&verb=WRITE$/);
  await expect(page.getByText("Meera Kapoor can write table main.ops.other.")).toBeVisible();
});

test("without an object nothing is asked; Give access names the person and asks for the object", async ({ page }) => {
  const stubs = await open(page, id("Meera Kapoor"), "", {
    [`GET ${WS}/grants`]: { json: GRANTS },
    [EXPLAIN]: { json: { allowed: true, chain: [] } },
  });
  expect(sentTo(stubs, "POST", `${WS}/access:explain`)).toHaveLength(0);
  await page.getByRole("button", { name: "Give access" }).click();
  const dialog = page.getByRole("dialog", { name: "Give access to Meera Kapoor" });
  await dialog.getByRole("button", { name: "Give access" }).click();
  expect(sentTo(stubs, "POST", `${WS}/grants`)).toHaveLength(0);
  const on = dialog.getByRole("textbox", { name: "On", exact: true });
  await expect(on).toBeFocused();
  await on.fill(OBJECT);
  await fitsEverywhere(page, dialog, { modal: true });
  await dialog.getByRole("button", { name: "Give access" }).click();
  await expect(dialog).toBeHidden();
  const [sent] = sentTo(stubs, "POST", `${WS}/grants`);
  expect(JSON.stringify(sent?.request.postDataJSON())).toContain(id("Meera Kapoor"));
  await expect(page.getByRole("status").filter({ hasText: "Meera Kapoor" })).toBeVisible();
});

test("Activity reads the person's records only when it is opened, and says that is recorded", async ({ page }) => {
  const who = id("Asha Rao");
  const stubs = await open(page, who);
  expect(sentTo(stubs, "GET", `${WS}/audit`)).toHaveLength(0);
  await tabs(page, "Asha Rao").getByRole("link", { name: "Activity" }).click();
  await expect(page.getByText("Opening this list is recorded.")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Person" })).toHaveCount(0);
  await expect.poll(() => sentTo(stubs, "GET", `${WS}/audit`).length).toBeGreaterThan(0);
  for (const s of sentTo(stubs, "GET", `${WS}/audit`))
    expect(new URL(s.request.url()).searchParams.get("principal")).toBe(who);
});

test("a record opened on Activity stays on the person's page: the address keeps the tab, and Back closes it", async ({
  page,
}) => {
  const who = id("Asha Rao");
  await open(page, who, "?tab=activity&time=30d");
  const here = `/w/acme/access/${who}?tab=activity&time=30d`;
  const main = page.getByRole("main");
  const record = page.getByRole("complementary");
  await main.locator(`a[href*="record=${AUDIT_FIRST[2]!.id}"]`).click();
  await expect(record).toBeVisible();
  await expect(record).toContainText("secret.update");
  await expect(page).toHaveURL(`${here}&record=${AUDIT_FIRST[2]!.id}`);
  await page.goBack();
  await expect(record).toHaveCount(0);
  await expect(page).toHaveURL(here);
});

test("Groups lists the person's groups for an organization admin and is absent for anyone else", async ({ page }) => {
  await open(page, id("Asha Rao"), "?tab=groups");
  await expect(page.getByRole("list", { name: "Groups of Asha Rao" }).getByRole("link")).toHaveText(["platform"]);
  await page.unrouteAll();
  const stubs = await open(page, id("Asha Rao"), "?tab=groups", {
    "GET /api/v1/me": { json: { ...ME, organization_admin: false } },
  });
  await expect(tabs(page, "Asha Rao").getByRole("link")).toHaveCount(2);
  await expect(tabs(page, "Asha Rao").getByRole("link", { name: "Can reach" })).toHaveAttribute("aria-current", "page");
  expect(stubs.sent.filter((s) => s.path.startsWith("/api/v1/org/people"))).toHaveLength(0);
});

test("a team has no Activity, and its role is shown", async ({ page }) => {
  await open(page, id("data-eng"));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("data-eng");
  await expect(tabs(page, "data-eng").getByRole("link")).toHaveText(["Can reach"]);
});

test("a person in only through a group has a page: the role says which group, and there is no Remove", async ({
  page,
}) => {
  await open(page, THROUGH_TEAM.id, "", {
    [`GET ${WS}/members`]: { json: { items: [...WS_MEMBERS.items, THROUGH_TEAM] } },
  });
  const main = page.getByRole("main");
  await expect(main).toContainText("Operator, through data-eng");
  await page.getByRole("button", { name: "More actions: Priya Shah" }).click();
  await expect(page.getByRole("menuitem")).toHaveText(["Open the account"]);
  await page.keyboard.press("Escape");
  await fitsEverywhere(page, main);
});

test("removing the person goes back to the list; a refusal stays and says so", async ({ page }) => {
  const path = `${WS}/members/${id("Lena Fischer")}`;
  const remove = async () => {
    await page.getByRole("button", { name: "More actions: Lena Fischer" }).click();
    await page.getByRole("menuitem", { name: "Remove from this workspace" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  };
  await open(page, id("Lena Fischer"), "", { [`DELETE ${path}`]: { status: 409, json: ERROR("conflict") } });
  await remove();
  await expect(page.getByText(/Lena Fischer was not removed/)).toBeVisible();
  await page.unrouteAll();
  const stubs = await open(page, id("Lena Fischer"));
  await remove();
  await expect(page).toHaveURL(/\/w\/acme\/access$/);
  expect(sentTo(stubs, "DELETE", path)).toHaveLength(1);
});

test("not found: a principal that is not a member, and a caller who is not a workspace admin", async ({ page }) => {
  await open(page, "usr_nobody");
  await expect(page.getByText("There is no such member in this workspace.")).toBeVisible();
  await page.unrouteAll();
  const stubs = await open(page, id("Asha Rao"), "", {
    [`GET ${WS}/me/capabilities`]: {
      json: { ...CAPABILITIES, pages: CAPABILITIES.pages.filter((p) => p !== "access") },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Not found");
  expect(sentTo(stubs, "GET", `${WS}/members`)).toHaveLength(0);
});
