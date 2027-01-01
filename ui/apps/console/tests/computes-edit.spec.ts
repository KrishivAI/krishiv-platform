// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Changing a compute's settings, and a save that meets another change.
import { expect, test, type Page, type Request } from "@playwright/test";
import { COMPUTES } from "./stubs";
import { open } from "./computes-page";

test("edit sends only what changed, with If-Match", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m/edit", {
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": {
      json: { ...COMPUTES.items[0], idle_timeout: null, generation: 8 },
    },
  });
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Edit etl-m");
  await expect(page.getByLabel("Size", { exact: true })).toBeDisabled();
  await expect(page.getByRole("radio", { name: "15 minutes" })).toBeChecked();
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  const patch = stubs.sent.find((s) => s.method === "PATCH");
  expect(patch?.request.headers()["if-match"]).toBe('"7"');
  expect(patch?.request.postDataJSON()).toEqual({ idle_timeout: null });
});

const ETL = COMPUTES.items[0]!;

const CONFLICT = {
  status: 412,
  json: { error: { code: "conflict", message: "changed since read", support_id: "stub-412" } },
};

test("while a save is pending the fields take no typing, and come back with its answer", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  let answer: () => void = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fulfill(CONFLICT);
  });
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("button", { name: "Saving" })).toBeDisabled();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeDisabled();
  answer();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeEnabled();
});

/** Answers one method of etl-m in turn: each call takes the next answer (the last one repeats). Returns the
 * requests it answered (the stubs' `sent` does not see a route added after them). */

async function sequence(page: Page, method: string, answers: { status?: number; json: unknown }[]) {
  const seen: Request[] = [];
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== method) return route.fallback();
    seen.push(route.request());
    const a = answers[Math.min(seen.length - 1, answers.length - 1)]!;
    await route.fulfill({ status: a.status ?? 200, json: a.json });
  });
  return seen;
}

test("after a save the list shows the new value (the whole compute branch is read again)", async ({ page }) => {
  let saved = false;
  const stubs = await open(page, "/w/acme/computes?open=etl-m");
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes?*", async (route) => {
    if (!saved || new URL(route.request().url()).searchParams.get("usable") === "1") return route.fallback();
    await route.fulfill({
      json: { items: COMPUTES.items.map((c) => (c.name === "etl-m" ? { ...c, idle_timeout: null } : c)) },
    });
  });
  await page.route("**/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    saved = true;
    await route.fulfill({ json: { ...ETL, idle_timeout: null, generation: 8 } });
  });
  const idle = page
    .getByRole("complementary", { name: "etl-m" })
    .getByRole("definition")
    .filter({ hasText: /^(15 minutes|Never)$/ });
  await expect(idle).toHaveText("15 minutes");
  await page.goto("/w/acme/computes/etl-m/edit");
  await stubs.settled();
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  await page.getByRole("main").getByRole("link", { name: "Computes", exact: true }).click();
  await page.getByRole("main").getByRole("button", { name: "etl-m", exact: true }).click();
  await expect(idle).toHaveText("Never");
});

test("a 412 from a start between the open and the save is sent again on the new version", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  // The page has read the compute: only a read after this meets the other change.
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("8");
  await sequence(page, "GET", [{ json: { ...ETL, state: "stopped", generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [CONFLICT, { json: { ...ETL, idle_timeout: null, generation: 10 } }]);
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"7"', '"9"']);
  expect(patches.map((p) => p.postDataJSON())).toEqual([{ idle_timeout: null }, { idle_timeout: null }]);
});

test("a 412 from a change to the same field keeps what was typed, names their value; the next save goes on the new version", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  // The page has read the compute: only a read after this meets the other change.
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("8");
  await sequence(page, "GET", [{ json: { ...ETL, idle_timeout: 3600, generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [CONFLICT, { json: { ...ETL, idle_timeout: null, generation: 10 } }]);
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Someone else changed these since you opened the page, and so did you: Stop when idle for: 1 hour. The form keeps your values: check them against theirs, then save again.",
  );
  await expect(page.getByRole("alert")).toBeFocused();
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeChecked();
  expect(patches).toHaveLength(1);
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches).toHaveLength(2);
  expect(patches[1]?.headers()["if-match"]).toBe('"9"');
  expect(patches[1]?.postDataJSON()).toEqual({ idle_timeout: null });
});

test("a 412 from a change to a field this person did not touch shows it, and the next save sends only this person's change", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/etl-m/edit");
  // The page has read the compute: only a read after this meets the other change.
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("8");
  const theirs = { ...ETL, limits: { ...ETL.limits, concurrency: 12 }, generation: 9 };
  await sequence(page, "GET", [{ json: theirs }]);
  const patches = await sequence(page, "PATCH", [
    CONFLICT,
    { json: { ...theirs, idle_timeout: null, generation: 10 } },
  ]);
  await page.getByRole("radio", { name: /^Never/ }).check();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByRole("alert")).toHaveText(
    "Someone else changed Queries at once since you opened the page: the form now shows their values, and your save leaves them as they are.",
  );
  await expect(page.getByLabel("Queries at once", { exact: true })).toHaveValue("12");
  await expect(page.getByRole("radio", { name: /^Never/ })).toBeChecked();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page).toHaveURL(/\/w\/acme\/computes\/etl-m$/);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"7"', '"9"']);
  expect(patches[1]?.postDataJSON()).toEqual({ idle_timeout: null });
});

test("a refusal of a field in the closed section opens it and takes the focus", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m/edit", {
    "PATCH /api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m": {
      status: 422,
      json: {
        error: {
          code: "KRISHIV_COMPUTE_ENGINE_VERSION_UNAVAILABLE",
          message: "Version 0.3.9 is not available.",
          support_id: "req_3",
        },
      },
    },
  });
  const section = page.getByRole("heading", { name: "Engine, limits and where it runs" });
  const version = page.getByLabel("Version", { exact: true });
  const pin = page.getByRole("radio", { name: "Pin a version" });
  if (!(await pin.isVisible())) await section.click();
  await pin.check();
  await version.fill("0.3.9");
  await section.click();
  await expect(version).toBeHidden();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Version 0.3.9 is not available.")).toBeVisible();
  await expect(version).toBeFocused();
});
