// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { DEFAULT, isOpen, MIN, parseLayout, resized, roomFor, START, widths } from "./section-size.ts";

const BOTH = { left: true, right: true };

describe("the sections beside a page", () => {
  it("start at their own widths, the right one closed on a small window and both on a tablet", () => {
    expect(widths(DEFAULT, BOTH, 1440)).toEqual({ left: 260, right: 340 });
    expect(widths(DEFAULT, BOTH, 1100)).toEqual({ left: 260, right: 0 });
    expect(widths(DEFAULT, BOTH, 800)).toEqual({ left: 0, right: 0 });
    expect(widths(DEFAULT, { left: false, right: true }, 1440)).toEqual({ left: 0, right: 340 });
  });
  it("leave the page its room, the right one giving way first", () => {
    const wide = { width: { left: 500, right: 600 }, open: { left: true, right: true } };
    expect(widths(wide, BOTH, 1440)).toEqual({ left: 500, right: 1440 - 74 - 320 - 500 });
    expect(widths(wide, BOTH, 900).right).toBe(MIN);
  });
  it("close when dragged under half the least width, and keep the width for the next time", () => {
    const wide = resized(DEFAULT, "left", 400, roomFor(1440, 340));
    expect(wide.width.left).toBe(400);
    const closed = resized(wide, "left", 60, 700);
    expect(isOpen(closed, "left", 1440)).toBe(false);
    expect(closed.width.left).toBe(400);
    expect(resized(closed, "left", MIN, 700).width.left).toBe(MIN);
    expect(resized(DEFAULT, "right", 100, 700).width.right).toBe(MIN);
    expect(resized(DEFAULT, "right", 5000, 700).width.right).toBe(700);
  });
  it("are remembered, and start again where the store holds something else", () => {
    const own = resized(DEFAULT, "right", 420, 700);
    expect(parseLayout(JSON.stringify(own))).toEqual(own);
    for (const bad of [null, "", "{", "7", '{"width":{"left":"wide","right":-4},"open":{"left":1}}'])
      expect(parseLayout(bad)).toEqual({ width: START, open: {} });
  });
});
