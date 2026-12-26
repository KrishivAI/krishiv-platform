// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { elapsed, spanOf, ticks } from "./timeline.ts";
import { markOf } from "./state.ts";

const [S, MIN, H, D] = [1000, 60_000, 3_600_000, 86_400_000];
const ok = { word: "Succeeded", tone: "ok" } as const;

it("marks round times, few enough to read, for any length", () => {
  expect(ticks(4 * MIN)).toEqual([0, MIN, 2 * MIN, 3 * MIN]);
  expect(ticks(0)).toEqual([0]);
  for (let length = 1; length < 1000 * D; length = length * 1.7 + 1) {
    const at = ticks(length);
    expect(at.length).toBeLessThanOrEqual(6);
    if (length >= 2 * S) expect(at.length).toBeGreaterThanOrEqual(2);
    expect(at[at.length - 1]).toBeLessThanOrEqual(length * 0.88);
  }
});

it("writes the time since the start", () => {
  expect([0, 30 * S, 90 * MIN, 2 * D, 2 * H].map(elapsed)).toEqual(["0 s", "30 s", "1 h 30 min", "2 d", "2 h"]);
});

it("spans from the first start to the last end, or to now while something runs", () => {
  expect(spanOf([], 9)).toBeUndefined();
  const done = { from: 5, to: 8, title: "1", state: ok };
  expect(spanOf([{ ...done, from: 2, to: 4 }, done], 99)).toEqual({ from: 2, to: 8 });
  expect(spanOf([done, { ...done, from: 9, to: undefined }], 20)).toEqual({ from: 5, to: 20 });
  // A clock behind the server's: never an end before the start.
  expect(spanOf([{ ...done, from: 9, to: undefined }], 3)).toEqual({ from: 9, to: 9 });
});

it("gives states of one colour family their own marks", () => {
  const marks = (["ok", "warn", "err", "info"] as const).map((tone) => markOf({ word: "", tone, busy: true }));
  expect(marks).toEqual(["ok", "warn", "err", "run"]);
  expect(markOf({ word: "Queued", tone: "plain", busy: true })).toBe("wait");
  expect(markOf({ word: "Skipped", tone: "plain", busy: false })).toBe("none");
});
