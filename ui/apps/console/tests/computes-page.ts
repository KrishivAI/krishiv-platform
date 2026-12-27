// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the specs of the Compute pages share: the page opened on the stubs, and a viewer's computes.
import { test, type Page } from "@playwright/test";
import { SERVED, type ServedPart } from "../src/lib/computes/served";
import { NOW, stubApi, type Overrides } from "./stubs";

/** Skips a test of a part the server does not answer yet; RT2-j opens the part in `SERVED`, and its tests run again. */
export const notYet = (part: ServedPart) => test.skip(!SERVED[part], `RT2-j: the server does not answer ${part} yet`);

/** One of the compute's views: the tabs are links in a navigation. */
export const tabOf = (page: Page, name: string | RegExp) =>
  page.getByRole("navigation", { name: "Compute views" }).getByRole("link", { name });

export async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
