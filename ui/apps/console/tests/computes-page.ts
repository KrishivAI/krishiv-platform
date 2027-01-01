// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the specs of the Compute pages share: the page opened on the stubs.
import type { Page } from "@playwright/test";
import { NOW, stubApi, type Overrides } from "./stubs";

export async function open(page: Page, path: string, overrides: Overrides = {}) {
  await page.clock.setFixedTime(new Date(NOW));
  const stubs = await stubApi(page, overrides);
  await page.goto(path);
  await stubs.settled();
  return stubs;
}
