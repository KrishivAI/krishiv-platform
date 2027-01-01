// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it, vi } from "vitest";
import { maySignOut } from "./unsaved.ts";

it("signs out without a question when nothing is unsaved", () => {
  const ask = vi.fn();
  expect(maySignOut(ask, new EventTarget())).toBe(true);
  expect(ask).not.toHaveBeenCalled();
});

it.each([true, false])("asks when a page holds unsaved work, and does as answered: %s", (answer) => {
  const page = new EventTarget();
  page.addEventListener("beforeunload", (e) => e.preventDefault());
  const ask = vi.fn(() => answer);
  expect(maySignOut(ask, page)).toBe(answer);
  expect(ask).toHaveBeenCalledOnce();
});
