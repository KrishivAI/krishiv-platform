// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame when a page's code is missing, after a release for example.
import { expect, test, type Page, type Request } from "@playwright/test";
import { refuseNewChunks } from "./chunks";
import { stubApi } from "./stubs";

async function replaceRelease(page: Page, fixed: boolean) {
  const stubs = await stubApi(page);
  const seen = new Set<string>();
  const record = (r: Request) => seen.add(r.url());
  page.on("request", record);
  await page.goto("/w/acme");
  await stubs.settled();
  page.off("request", record);
  const loaded = new Set(seen);
  const documents: string[] = [];
  page.on("request", (r) => {
    if (r.resourceType() === "document") documents.push(new URL(r.url()).pathname);
  });
  await page.route("**/_app/immutable/nodes/**", (route) => {
    if (loaded.has(route.request().url()) || (fixed && documents.length > 0)) return route.fallback();
    return route.fulfill({ status: 404, body: "" });
  });
  // A client navigation to a page whose chunk was not loaded: a link the router follows in the page.
  await page.evaluate(() => {
    const a = document.createElement("a");
    a.href = "/device?code=WDJB-MJHT";
    a.textContent = "device";
    document.body.append(a);
    a.click();
  });
  return documents;
}

test("resting the pointer on a link whose page is missing leaves the open page as it is", async ({ page }) => {
  const chunks = await refuseNewChunks(page);
  const stubs = await stubApi(page);
  await page.goto("/w/acme");
  await stubs.settled();
  const documents: string[] = [];
  page.on("request", (r) => {
    if (r.resourceType() === "document") documents.push(new URL(r.url()).pathname);
  });
  chunks.failing = true;
  const link = page.getByRole("main").getByRole("link", { name: "New query" });
  await link.hover();
  await expect.poll(() => chunks.refused).toBeGreaterThan(0);
  await stubs.idle();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^Good (morning|afternoon|evening), Asha$/);
  expect(documents).toEqual([]);
  // The new files are there: the click asks for them again and opens the page.
  chunks.failing = false;
  await link.click();
  await expect(page).toHaveURL(/\/w\/acme\/sql$/);
  await expect(page.getByRole("heading", { level: 1 })).not.toHaveText("Something went wrong");
});

test("a missing chunk loads the page being opened from the server, once", async ({ page }) => {
  const documents = await replaceRelease(page, true);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Confirm the sign-in from your terminal");
  expect(documents).toEqual(["/device"]);
});

test("a chunk still missing after that one load shows the error page, with no development build named", async ({
  page,
}) => {
  const documents = await replaceRelease(page, false);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Something went wrong");
  await expect(
    page.getByText("This page did not load. Reload it, or go back to the start page.", { exact: true }),
  ).toBeVisible();
  // The test build is `0.0.0-dev` (vite.config.ts): a development build is never named to a person.
  await expect(page.locator("main")).not.toContainText("dev");
  await expect(page.locator("main")).not.toContainText("Version");
  expect(documents).toEqual(["/device"]);
});
