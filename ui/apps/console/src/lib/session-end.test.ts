// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, expect, test, vi } from "vitest";

/** The module as another tab loads it: its own copy, with its own id. */
async function tab() {
  vi.resetModules();
  return import("./session-end");
}

const stops: (() => void)[] = [];
afterEach(() => stops.splice(0).forEach((stop) => stop()));

test("signing out tells the other tabs, and not the tab that signed out", async () => {
  const [here, there] = [await tab(), await tab()];
  const own = vi.fn();
  const other = vi.fn();
  stops.push(here.onSessionEnded(own), there.onSessionEnded(other));
  here.tellSessionEnded();
  await vi.waitFor(() => expect(other).toHaveBeenCalledTimes(1));
  expect(own).not.toHaveBeenCalled();
});
