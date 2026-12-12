// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// U5's timing budgets. These run in the `timing` project, after every other test and with nothing else in the
// browser, so a loaded runner's parallel workers do not count against the page (2.1-2.3 s in the full suite on a
// busy krishiv1, under the budget alone). The budget itself is never raised to absorb load.
import { expect, test } from "@playwright/test";
import { stubApi } from "./stubs";

test("first page usable within U5's 1.5 s (largest contentful paint, laptop)", async ({ page }) => {
  await stubApi(page);
  // LCP candidates come one after another as larger content paints: record every one from the start, and read the
  // latest only once the page is done (rendered, network quiet, two more frames painted), not the first delivered.
  await page.addInitScript(() => {
    const w = window as unknown as { __lcp: number[] };
    w.__lcp = [];
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) w.__lcp.push(e.startTime);
    }).observe({ type: "largest-contentful-paint", buffered: true });
  });
  await page.goto("/login");
  // UI-B's sign-in page is usable once the organization's heading and the password form are on it.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Sign in");
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
  await page.waitForLoadState("networkidle");
  const lcp = await page.evaluate(
    () =>
      new Promise<number>((done) => {
        requestAnimationFrame(() =>
          requestAnimationFrame(() => {
            const all = (window as unknown as { __lcp: number[] }).__lcp;
            done(all[all.length - 1] ?? Number.POSITIVE_INFINITY);
          }),
        );
      }),
  );
  console.log(`LCP ${Math.round(lcp)} ms`);
  expect(lcp).toBeLessThan(1500);
});
