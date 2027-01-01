// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { sameSession } from "#lib/person.ts";
import type { Check } from "./saved.ts";

/** For a window that sends what was asked: cancelled before the request went out, it sends nothing. */
export function unlessClosed(): { check: () => Check; close: (then: () => void) => void } {
  let closed = false;
  return {
    check() {
      const mine = sameSession();
      return async (because) => {
        await mine(because);
        if (closed) throw because ?? new Error("The window was closed.");
      };
    },
    close(then) {
      closed = true;
      then();
    },
  };
}
