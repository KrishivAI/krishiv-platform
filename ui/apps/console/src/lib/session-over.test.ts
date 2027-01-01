// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { leaveSession, leavesSession } from "./session-over.ts";

describe("leavesSession", () => {
  const to = (id: string | null) => ({ route: { id } });
  it("is true for the pages before sign-in", () => {
    expect(leavesSession(to("/(public)/login"))).toBe(true);
    expect(leavesSession(to("/(public)/enrol"))).toBe(true);
  });
  it("is false for the console's pages, for an unknown one and for a page that is closed", () => {
    expect(leavesSession(to("/(app)/w/[ws]/jobs"))).toBe(false);
    expect(leavesSession(to(null))).toBe(false);
    expect(leavesSession(null)).toBe(false);
  });
  // Last, as it holds for the rest of the page's life.
  it("is true for every move once the person signed out", () => {
    const load = vi.fn();
    leaveSession(load);
    expect(load).toHaveBeenCalledExactlyOnceWith("/login");
    expect(leavesSession(null)).toBe(true);
  });
});
