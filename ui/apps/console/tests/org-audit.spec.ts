// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's Audit page: what differs from a workspace's (`audit.spec.ts` covers the shared trail, and
// `frame-admin.spec.ts` that anyone but an organization administrator gets "Not found").
import { expect, test, type Page } from "@playwright/test";
import { NOW, stubApi } from "./stubs";
import { INSTALLATION_AUDIT, ORG_AUDIT } from "./stubs-audit";

const PATH = "/api/v1/org/audit";
const INSTALLATION = "/api/v1/org/system/audit";
const PRIYA = "usr_01jde6x3rgf8xsrbaebxn7q35d";

async function open(page: Page) {
  await page.clock.install({ time: new Date(NOW) });
  const stubs = await stubApi(page);
  await page.goto("/org/audit");
  await stubs.settled();
  const reads = () => stubs.sent.filter((s) => s.path === PATH).map((s) => new URL(s.request.url()).searchParams);
  return { stubs, reads };
}
const rows = (page: Page) => page.locator(".au-list li");
const find = (page: Page, label: string) => page.getByRole("combobox", { name: label });

test("the organization's own records, read once and never by itself", async ({ page }) => {
  const streams: string[] = [];
  page.on("request", (r) => {
    const path = new URL(r.url()).pathname;
    if (path.endsWith("/events")) streams.push(path);
  });
  const { stubs, reads } = await open(page);
  await expect(page).toHaveTitle("Audit log · Settings · Krishiv Console");
  await expect(rows(page)).toHaveCount(ORG_AUDIT.length);
  await expect(rows(page).nth(0)).toContainText("Asha Rao looked at what Priya Shah did");
  await expect(rows(page).nth(1)).toContainText("Asha Rao added Priya Shah to the team data-eng");
  await expect(rows(page).nth(2)).toContainText("Someone could not sign in");
  await page.evaluate(() => {
    document.dispatchEvent(new Event("visibilitychange"));
    window.dispatchEvent(new Event("focus"));
  });
  await page.clock.runFor("30:00");
  await stubs.idle();
  expect(reads()).toHaveLength(1);
  expect(streams).toEqual([]);
  // Nothing of a workspace's trail is asked for here.
  expect(stubs.sent.filter((s) => /^\/api\/v1\/w\/[^/]+\/audit/.test(s.path))).toEqual([]);
});

test("the find box offers people and service principals; a search goes into the address", async ({ page }) => {
  const { reads } = await open(page);
  const box = find(page, "Find a person or change");
  await box.fill("ci-de");
  await expect(page.getByRole("listbox").getByRole("option")).toHaveText(["ci-deploy"]);
  await box.fill("asha");
  await expect(page.getByRole("listbox").getByRole("option")).toHaveText(["Asha Rao (you)"]);
  await box.fill("priya");
  await page.getByRole("option", { name: "Priya Shah" }).click();
  await expect(page).toHaveURL(`/org/audit?principal=${PRIYA}`);
  await expect.poll(() => reads().length).toBe(2);
  expect(reads()[1]?.get("principal")).toBe(PRIYA);
});

test("the installation's records are a tab of their own, kept in the address", async ({ page }) => {
  const { stubs, reads } = await open(page);
  const installation = () => stubs.sent.filter((s) => s.path === INSTALLATION);
  // Each read is recorded, so the tab that is not open is not read.
  expect(installation()).toHaveLength(0);
  await page.getByRole("link", { name: "Installation", exact: true }).click();
  await expect(page).toHaveURL("/org/audit?trail=installation");
  await expect(rows(page)).toHaveCount(INSTALLATION_AUDIT.length);
  await expect(rows(page).filter({ hasText: "Krishiv made" })).toBeVisible();
  expect(installation()).toHaveLength(1);

  // A search stays on the tab.
  const box = find(page, "Find a table or change");
  await box.click();
  await expect(page.getByRole("listbox").getByRole("option")).toHaveText(["Refused", "Failed"]);
  await page.getByRole("option", { name: "Failed" }).click();
  await expect(page).toHaveURL("/org/audit?trail=installation&outcome=failed");
  await expect.poll(() => installation().length).toBe(2);
  const asked = new URL(installation()[1]!.request.url());
  expect(asked.searchParams.get("outcome")).toBe("failed");
  expect(reads()).toHaveLength(1);

  // The other tab starts with no search.
  await page.getByRole("link", { name: "Organization", exact: true }).click();
  await expect(page).toHaveURL("/org/audit");
  await expect(page.getByRole("link", { name: "Organization", exact: true })).toHaveAttribute("aria-current", "page");
  await expect(rows(page)).toHaveCount(ORG_AUDIT.length);
});
