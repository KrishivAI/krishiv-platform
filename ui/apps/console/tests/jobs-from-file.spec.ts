// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A new job from a SQL file of the person's files (`jobs/new?file=`): its text is read through the data plane.
import { expect, test, type Page, type Route } from "@playwright/test";
import { followLink, MAY_CREATE_JOB, stubApi, WORKSPACES } from "./stubs";

/** `files` (path → text) on the data plane; a path added to the returned set answers its reads with 503. */
async function openFile(page: Page, path: string, files: Record<string, string>) {
  const failRead = new Set<string>();
  const stubs = await stubApi(page, MAY_CREATE_JOB);
  await page.route(
    (url) => url.pathname === "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/tickets",
    (route: Route) => {
      const at = encodeURIComponent(String((route.request().postDataJSON() as { path: string }).path));
      return route.fulfill({
        json: { ticket: "tk-1", url: `/data/v1/acme/me.files/${at}`, expires_at: "2026-11-29T18:00:00Z" },
      });
    },
  );
  await page.route(
    (url) => url.pathname.startsWith("/data/v1/acme/me.files/"),
    (route: Route) => {
      const at = decodeURIComponent(new URL(route.request().url()).pathname.slice("/data/v1/acme/me.files/".length));
      if (failRead.has(at))
        return route.fulfill({ status: 503, json: { error: { code: "UNAVAILABLE", message: "down" } } });
      return route.fulfill({ body: files[at] ?? "", headers: { "Content-Type": "text/plain", ETag: '"t1"' } });
    },
  );
  await page.goto(path);
  await stubs.settled();
  return { failRead };
}

test("the note on the file is announced: its live region is there before the text", async ({ page }) => {
  await openFile(page, "/w/acme/jobs", { "a.sql": "SELECT 1" });
  await page.addInitScript(() => {
    // Every text a live region already held when it came into the page: a screen reader does not announce those.
    const silent: string[] = [];
    Object.assign(window, { silent });
    new MutationObserver((records) => {
      for (const node of records.flatMap((r) => [...r.addedNodes])) {
        if (!(node instanceof Element)) continue;
        for (const el of [node, ...node.querySelectorAll("*")])
          if (el.getAttribute("role") === "status" && el.textContent?.trim()) silent.push(el.textContent.trim());
      }
    }).observe(document, { childList: true, subtree: true });
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  const note = page.getByRole("status").filter({ hasText: "The statement is a copy of a.sql." });
  await expect(note).toBeVisible();
  await expect(page.getByLabel("Statement 1")).toHaveValue("SELECT 1");
  const silent = await page.evaluate(() => (window as unknown as { silent: string[] }).silent);
  expect(silent.filter((t) => t.includes("a.sql"))).toEqual([]);
});

test("a new job's file is read in the workspace the job is saved in, also when the name goes to another one", async ({
  page,
}) => {
  await openFile(page, "/w/acme/jobs", {
    "a.sql": "SELECT 1",
    "b.sql": "SELECT 2",
  });
  await page.goto("/w/acme/jobs/new");
  await expect(page.getByLabel("Runs on")).toBeVisible();
  const [acme, beta] = WORKSPACES.items;
  let names = 0;
  await page.route(
    (url) => url.pathname === "/api/v1/org/workspaces",
    (route) => {
      names++;
      return route.fulfill({
        json: {
          items: [
            { ...acme, name: "acme-old" },
            { ...beta, name: "acme" },
          ],
        },
      });
    },
  );
  // The names are read anew once the person is back on the page.
  await page.clock.setFixedTime(new Date(Date.now() + 120_000));
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
  await expect.poll(() => names).toBeGreaterThan(0);
  const ticket = page.waitForRequest((r) => r.method() === "POST" && r.url().endsWith("/tickets"));
  await followLink(page, "/w/acme/jobs/new?file=b.sql");
  expect(new URL((await ticket).url()).pathname).toBe(`/api/v1/w/${acme?.id}/tickets`);
});

test("a statement typed while the file is read stays, and is not called a copy of the file", async ({ page }) => {
  await openFile(page, "/w/acme/jobs", { "a.sql": "SELECT 1" });
  let read = () => {};
  const held = new Promise<void>((done) => (read = done));
  await page.route("**/data/v1/acme/me.files/**", async (route) => {
    if (route.request().method() === "GET") await held;
    await route.fallback();
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  await page.getByLabel("Statement 1").fill("SELECT 2");
  read();
  await expect(page.getByLabel("Statement 1")).toHaveValue("SELECT 2");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("a");
  await expect(page.getByText("The statement is a copy of a.sql.")).toHaveCount(0);
});

test("on a phone the file is read into the step on show, also when it comes late, and stays away once cleared", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openFile(page, "/w/acme/jobs", { "a.sql": "SELECT 1" });
  let read = () => {};
  const held = new Promise<void>((done) => (read = done));
  await page.route("**/data/v1/acme/me.files/**", async (route) => {
    if (route.request().method() === "GET") await held;
    await route.fallback();
  });
  await page.goto("/w/acme/jobs/new?file=a.sql");
  const statement = page.getByLabel("Statement 1");
  await expect(statement).toHaveValue("");
  // Back at the form while the file is still read, then into the step again.
  await page.goBack();
  await page.goForward();
  read();
  await expect(statement).toHaveValue("SELECT 1");
  await statement.fill("");
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(statement).toHaveValue("");
});

test("a new job whose file cannot be read says so and stays empty", async ({ page }) => {
  const fs = await openFile(page, "/w/acme/jobs", { "a.sql": "SELECT 1" });
  fs.failRead.add("a.sql");
  await page.goto("/w/acme/jobs/new?file=a.sql");
  await expect(page.getByRole("alert")).toContainText("a.sql could not be read");
  await expect(page.getByLabel("Statement 1")).toHaveValue("");
  await page.getByRole("main").getByRole("button", { name: "Settings", exact: true }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("");
});
