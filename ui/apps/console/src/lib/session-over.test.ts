// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import { leaveSession, leavesSession, mayNotHold, pageCovered } from "./session-over.ts";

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
  it("stays false under the cover: what is not saved still holds a tab that is closed", () => {
    pageCovered(true);
    expect(leavesSession(null)).toBe(false);
    expect(mayNotHold(null)).toBe(false);
    expect(mayNotHold(to("/(app)/w/[ws]/jobs"))).toBe(false);
    expect(mayNotHold(to("/(public)/login"))).toBe(true);
    pageCovered(false);
    expect(mayNotHold(to("/(public)/login"))).toBe(false);
  });
  it("lets nothing hold a load for another person", async () => {
    vi.resetModules();
    const fresh = await import("./session-over.ts");
    const load = vi.fn(() => expect(fresh.leavesSession(null)).toBe(true));
    fresh.reloadForOther(load);
    expect(load).toHaveBeenCalledOnce();
    expect(fresh.mayNotHold(null)).toBe(true);
  });
  // Last, as it holds for the rest of the page's life.
  it("is true for every move once the person signed out", () => {
    const load = vi.fn();
    leaveSession(load);
    expect(load).toHaveBeenCalledExactlyOnceWith("/login");
    expect(leavesSession(null)).toBe(true);
  });
});
