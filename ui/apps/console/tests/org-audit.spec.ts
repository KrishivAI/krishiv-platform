// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The organization's Audit page: what differs from a workspace's (`audit.spec.ts` covers the shared trail, and
// `frame.spec.ts` that anyone but an organization administrator gets "Not found").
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
const rows = (page: Page) => page.getByRole("region", { name: "Audit records" }).getByRole("row");
const form = (page: Page) => page.getByRole("search", { name: "Search the audit trail" });

test("the organization's own records, read once and never by itself", async ({ page }) => {
  const streams: string[] = [];
  page.on("request", (r) => {
    const path = new URL(r.url()).pathname;
    if (path.endsWith("/events")) streams.push(path);
  });
  const { stubs, reads } = await open(page);
  await expect(page).toHaveTitle("Audit · Admin · Krishiv Console");
  await expect(rows(page)).toHaveCount(ORG_AUDIT.length + 1);
  await expect(rows(page).filter({ hasText: "team.member_add" })).toContainText("data-eng");
  await expect(rows(page).filter({ hasText: "session.sign_in" })).toContainText("No signed-in person");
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

test("the Person field offers people and service principals; a search goes into the address", async ({ page }) => {
  const { reads } = await open(page);
  const person = form(page).getByLabel("Person");
  await expect(person.getByRole("option", { name: "ci-deploy" })).toBeAttached();
  await expect(person.getByRole("option", { name: /Asha Rao/ })).toHaveCount(1);
  await person.selectOption({ label: "Priya Shah" });
  await form(page).getByRole("button", { name: "Search", exact: true }).click();
  await expect(page).toHaveURL(`/org/audit?principal=${PRIYA}`);
  await expect.poll(() => reads().length).toBe(2);
  expect(reads()[1]?.get("principal")).toBe(PRIYA);
});

test("the installation's records are a tab of their own, kept in the address", async ({ page }) => {
  const { stubs, reads } = await open(page);
  const installation = () => stubs.sent.filter((s) => s.path === INSTALLATION);
  // Each read is recorded, so the tab that is not open is not read.
  expect(installation()).toHaveLength(0);
  await page.getByRole("tab", { name: "Installation" }).click();
  await expect(page).toHaveURL("/org/audit?trail=installation");
  await expect(rows(page)).toHaveCount(INSTALLATION_AUDIT.length + 1);
  await expect(rows(page).filter({ hasText: "install_authority.create" })).toBeVisible();
  expect(installation()).toHaveLength(1);

  // A search stays on the tab.
  await expect(form(page).getByLabel("Person")).toHaveCount(0);
  await form(page).getByLabel("Outcome").selectOption("failed");
  await form(page).getByRole("button", { name: "Search", exact: true }).click();
  await expect(page).toHaveURL("/org/audit?outcome=failed&trail=installation");
  await expect.poll(() => installation().length).toBe(2);
  const asked = new URL(installation()[1]!.request.url());
  expect(asked.searchParams.get("outcome")).toBe("failed");
  expect(reads()).toHaveLength(1);

  // The other tab starts with no search; the arrow keys move between them.
  await page.getByRole("tab", { name: "Installation" }).press("ArrowLeft");
  await expect(page).toHaveURL("/org/audit");
  await expect(page.getByRole("tab", { name: "Organization" })).toBeFocused();
  await page.getByRole("tab", { name: "Organization" }).press("End");
  await expect(page).toHaveURL("/org/audit?trail=installation");
  await expect(page.getByRole("tab", { name: "Installation" })).toBeFocused();
  await page.getByRole("tab", { name: "Installation" }).press("Home");
  await expect(page).toHaveURL("/org/audit");
  await expect(page.getByRole("tab", { name: "Organization" })).toBeFocused();
  await expect(rows(page)).toHaveCount(ORG_AUDIT.length + 1);
});
