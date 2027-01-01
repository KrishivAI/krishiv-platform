// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Engine and limits window of a compute, and a save that meets somebody else's change.
import { expect, test, type Page, type Request } from "@playwright/test";
import { COMPUTES } from "./stubs";
import { open } from "./computes-page";

const AT = "/api/v1/w/ws_01jde6x3rgf8xsrbaebxn7q37a/computes/etl-m";
const ETL = COMPUTES.items[0]!;
const CONFLICT = {
  status: 412,
  json: { error: { code: "conflict", message: "changed since read", support_id: "stub-412" } },
};
const limits = (more: Record<string, number>) => ({ ...ETL.limits, ...more });

const windowOf = (page: Page) => page.getByRole("dialog", { name: "Engine and limits" });
const atOnce = (page: Page) => windowOf(page).getByLabel("Queries at once", { exact: true });
const save = (page: Page) => windowOf(page).getByRole("button", { name: "Save" }).click();

/** Opens the window from the compute's page. */
async function change(page: Page) {
  await page.getByRole("button", { name: "Change", exact: true }).click();
  await expect(atOnce(page)).toHaveValue("8");
}

/** Answers one method of etl-m in turn: each call takes the next answer (the last one repeats). Returns the
 * requests it answered (the stubs' `sent` does not see a route added after them). */
async function sequence(page: Page, method: string, answers: { status?: number; json: unknown }[]) {
  const seen: Request[] = [];
  await page.route(`**${AT}`, async (route) => {
    if (route.request().method() !== method) return route.fallback();
    seen.push(route.request());
    const a = answers[Math.min(seen.length - 1, answers.length - 1)]!;
    await route.fulfill({ status: a.status ?? 200, json: a.json });
  });
  return seen;
}

test("only what changed is sent, with the version that was read; the page then shows it", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  let saved = false;
  let patch: Request | undefined;
  await page.route(`**${AT}`, async (route) => {
    const r = route.request();
    if (r.method() === "PATCH") {
      saved = true;
      patch = r;
    } else if (!saved) return route.fallback();
    await route.fulfill({ json: { ...ETL, limits: limits({ concurrency: 12 }), generation: 8 } });
  });
  await change(page);
  await atOnce(page).fill("12");
  await save(page);
  await expect(windowOf(page)).toHaveCount(0);
  expect(patch?.headers()["if-match"]).toBe('"7"');
  expect(patch?.postDataJSON()).toEqual({ limits: { concurrency: 12 } });
  await expect(page.getByRole("region", { name: "Engine and limits" }).getByRole("definition")).toHaveText([
    "Stable, 0.4.0",
    "12",
    "The engine's own limit",
    "The engine's own limit",
  ]);
});

test("the window opens from the list as well", async ({ page }) => {
  await open(page, "/w/acme/computes?open=etl-m");
  const details = page.getByRole("complementary", { name: "etl-m" });
  await details.getByRole("button", { name: "Change", exact: true }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Engine and limits" }).click();
  await expect(atOnce(page)).toHaveValue("8");
  await expect(page.getByRole("dialog")).toHaveCount(1);
});

test("while a save is pending the fields take no typing, and come back with its answer", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  let answer: () => void = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route(`**${AT}`, async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    await held;
    await route.fulfill({
      status: 422,
      json: { error: { code: "invalid", message: "Not now.", support_id: "stub-422" } },
    });
  });
  await change(page);
  await atOnce(page).fill("12");
  await save(page);
  await expect(atOnce(page)).toBeDisabled();
  answer();
  await expect(atOnce(page)).toBeEnabled();
  await expect(atOnce(page)).toHaveValue("12");
  await expect(windowOf(page).getByText("The engine and limits were not changed")).toBeVisible();
});

test("a value that cannot be sent is marked and takes the focus; nothing is sent", async ({ page }) => {
  const stubs = await open(page, "/w/acme/computes/etl-m");
  await change(page);
  await atOnce(page).fill("0");
  await save(page);
  await expect(atOnce(page)).toBeFocused();
  await expect(windowOf(page).getByText("Write a whole number above 0, or leave it empty.")).toBeVisible();
  expect(stubs.sent.some((s) => s.method === "PATCH")).toBe(false);
});

test("a start between the read and the save is no question: it is sent again on the new version", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  await change(page);
  await sequence(page, "GET", [{ json: ETL }, { json: { ...ETL, state: "stopped", generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [CONFLICT, { json: { ...ETL, generation: 10 } }]);
  await atOnce(page).fill("12");
  await save(page);
  await expect(windowOf(page)).toHaveCount(0);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"7"', '"9"']);
  expect(patches.map((p) => p.postDataJSON())).toEqual([
    { limits: { concurrency: 12 } },
    { limits: { concurrency: 12 } },
  ]);
});

test("a value that both changed is shown before anything is sent; the next save takes this person's", async ({
  page,
}) => {
  await open(page, "/w/acme/computes/etl-m");
  await change(page);
  await sequence(page, "GET", [{ json: { ...ETL, limits: limits({ concurrency: 20 }), generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [{ json: { ...ETL, generation: 10 } }]);
  await atOnce(page).fill("12");
  await save(page);
  await expect(
    windowOf(page).getByText("Someone else changed this just now to: 20. Check yours, then save again."),
  ).toBeVisible();
  await expect(atOnce(page)).toHaveValue("12");
  await expect(atOnce(page)).toBeFocused();
  expect(patches).toHaveLength(0);
  await save(page);
  await expect(windowOf(page)).toHaveCount(0);
  expect(patches.map((p) => p.headers()["if-match"])).toEqual(['"9"']);
  expect(patches[0]?.postDataJSON()).toEqual({ limits: { concurrency: 12 } });
});

test("somebody else's change to another value stays as it is", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  await change(page);
  await sequence(page, "GET", [{ json: { ...ETL, limits: limits({ time_limit_seconds: 600 }), generation: 9 } }]);
  const patches = await sequence(page, "PATCH", [{ json: { ...ETL, generation: 10 } }]);
  await atOnce(page).fill("12");
  await save(page);
  await expect(windowOf(page)).toHaveCount(0);
  expect(patches.map((p) => p.postDataJSON())).toEqual([{ limits: { concurrency: 12 } }]);
});

test("another compute that took the name meanwhile is not changed", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m");
  await change(page);
  await sequence(page, "GET", [{ json: { ...ETL, id: "cmp-99", generation: 7 } }]);
  const patches = await sequence(page, "PATCH", [{ json: ETL }]);
  await atOnce(page).fill("12");
  await save(page);
  await expect(windowOf(page).getByRole("alert")).toHaveText(
    "This compute was deleted, and another one has its name now. Nothing was changed.",
  );
  expect(patches).toHaveLength(0);
});

test("a version the server refuses is said at the version, which takes the focus", async ({ page }) => {
  await open(page, "/w/acme/computes/etl-m", {
    [`PATCH ${AT}`]: {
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
  await change(page);
  await windowOf(page)
    .getByRole("radio", { name: /^One version/ })
    .check();
  const version = windowOf(page).getByLabel("Version", { exact: true });
  await version.fill("0.3.9");
  await save(page);
  await expect(windowOf(page).getByText("Version 0.3.9 is not available.")).toBeVisible();
  await expect(version).toBeFocused();
});
