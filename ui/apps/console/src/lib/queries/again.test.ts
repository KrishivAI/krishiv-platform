// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, describe, expect, it } from "vitest";
import { draftAsked, drafts } from "#lib/sql/drafts.ts";
import { openMasked, openText } from "./again.ts";

describe("a query's text opened in the SQL page", () => {
  afterEach(() => {
    delete drafts["acme"];
    draftAsked.clear();
  });

  it("is the text that page shows next, not the tab that showed last", async () => {
    let asked = false;
    await openMasked("acme", "SELECT 1", async () => void (asked = draftAsked.has("acme")));
    expect(asked).toBe(true);
    expect(drafts["acme"]).toMatch(/^-- .*\nSELECT 1\n$/);
  });

  it("is not asked for any more after a move that did not happen", async () => {
    await expect(openText("acme", "SELECT 1", () => Promise.reject(new Error("no")))).rejects.toThrow("no");
    expect(draftAsked.has("acme")).toBe(false);
  });

  it("without a text goes nowhere", async () => {
    let moved = false;
    await expect(openMasked("acme", null, async () => void (moved = true))).rejects.toThrow();
    expect([moved, draftAsked.has("acme")]).toEqual([false, false]);
  });
});
