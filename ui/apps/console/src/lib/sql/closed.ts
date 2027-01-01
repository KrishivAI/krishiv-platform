// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { sameSession } from "#lib/person.ts";
import type { Check } from "./saved.ts";

/**
 * For a window that sends what was asked: cancelled before the request went out, it sends nothing. `open` is the
 * window's own state, which Cancel and Escape change at once; the dialog's `close` event comes only later.
 */
export function whileOpen(open: () => boolean): Check {
  const mine = sameSession();
  return async (because) => {
    await mine(because);
    if (!open()) throw because ?? new Error("The window was closed.");
  };
}
