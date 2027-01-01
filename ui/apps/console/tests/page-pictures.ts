// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// U6 visual change: every page at 4 widths x 2 themes against the committed pictures in tests/screens/ (a
// difference over 0.2% fails). Runs only in the pinned Playwright image (scripts/e2e-container.sh), so fonts
// are the same on every machine. A new page is added to its area's own `screens-<area>.spec.ts`.
import { expect, test, type Page } from "@playwright/test";
import { stubApi, type Overrides } from "./stubs";

// Before the heading check the test waits for the page's reads, so a slow runner cannot catch a page still loading
// (the assertion's limit is unchanged). A page in the frame (under /w/, /me, /org/) waits for the frame's reads
// (`stubs.settled()`: the caller's name, workspaces, capabilities, version). `reads`: the page's own API reads (the
// invite page shows "You were invited to Krishiv" until its invitation is read).
// `at`: the page clock for pages that show times (the computes stubs are written against NOW).
// `opens`: the name of the button that is pressed first, for the picture of the dialog it opens.
// `part`: a lazily loaded part of the page (`Lazy`), as a selector of its heading (see page-gates.ts).
// `then`: what the person does to reach a view that no address opens; `part` is then in that view.
type Screen = {
  name: string;
  path: string;
  ready: string | RegExp;
  at?: string;
  part?: string;
  reads?: string[];
  overrides?: Overrides;
  then?: (page: Page) => Promise<void>;
  opens?: string;
};
const inFrame = (path: string) => /^\/(w\/|me(\/|$)|org\/)/.test(path);

export function pagePictures(pages: Screen[]): void {
  test.skip(!process.env.KRISHIV_SCREENSHOTS, "screenshots run in the pinned container: scripts/e2e-container.sh");

  for (const { name, path, ready, at, part, reads = [], overrides, then, opens } of pages) {
    for (const theme of ["light", "dark"] as const) {
      for (const width of [390, 768, 1024, 1440]) {
        test.describe(`${name} ${theme} ${width}`, () => {
          test.use({ viewport: { width, height: 900 }, colorScheme: theme });
          test("matches its picture", async ({ page }) => {
            if (at) await page.clock.setFixedTime(new Date(at));
            const stubs = await stubApi(page, overrides);
            const answered = reads.map((read) => page.waitForResponse((r) => new URL(r.url()).pathname === read));
            await page.goto(path);
            await Promise.all(answered);
            if (inFrame(path)) await stubs.settled();
            await expect(page.getByRole("heading", { level: 1 })).toHaveText(ready);
            if (then) await then(page);
            if (part) await expect(page.locator(part)).toBeVisible();
            if (opens) {
              await page.getByRole("button", { name: opens }).click();
              await expect(page.getByRole("dialog").getByRole("heading").first()).toBeVisible();
            }
            await stubs.idle();
            await expect(page).toHaveScreenshot(`${name}-${theme}-${width}.png`, {
              fullPage: true,
              maxDiffPixelRatio: 0.002,
            });
          });
        });
      }
    }
  }
}
