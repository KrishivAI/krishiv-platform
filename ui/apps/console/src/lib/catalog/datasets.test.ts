// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { canUpdate, readsOf, stateText, workedMs, type DatasetState, type DatasetUpdate } from "./datasets.ts";

describe("a dataset's state", () => {
  it("has words, and one that is not known is shown as it is", () => {
    expect(stateText("fresh")).toEqual({ tone: "ok", text: "Up to date" });
    expect(stateText("loaded").note).toBeTruthy();
    expect(stateText("constructor")).toEqual({ tone: "plain", text: "constructor" });
  });
  it("offers an update to who may run it, unless nothing would run", () => {
    const of = (state: string, may_run = true) =>
      canUpdate({ state, pipeline: { id: "pl_1", name: "p", dataset: "a.b.c", may_run } } as DatasetState);
    expect(["fresh", "failed", "not_filled", "new_word"].map((s) => of(s))).toEqual([true, true, true, true]);
    expect(["paused", "blocked_by_policy"].map((s) => of(s))).toEqual([false, false]);
    expect(of("stale", false)).toBe(false);
    expect(canUpdate({ state: "stale" } as DatasetState)).toBe(false);
  });
});

it("counts the reads of the days that are known, and says nothing when none is", () => {
  expect(readsOf({ days: 30, usage: [{ day: "a" }, { day: "b", reads: 0 }, { day: "c", reads: 4 }] })).toEqual({
    reads: 4,
    known: 2,
  });
  expect(readsOf({ days: 30, usage: [{ day: "a" }] })).toBeUndefined();
  expect(readsOf(undefined)).toBeUndefined();
});

it("knows how long an update worked only when it saw both ends", () => {
  const update = { id: "plu_1", state: "completed", queued_at: "2026-11-28T10:00:00Z", reasons: [] } as DatasetUpdate;
  const started_at = "2026-11-28T10:00:02Z";
  expect(workedMs({ ...update, started_at, ended_at: "2026-11-28T10:00:05Z" })).toBe(3000);
  expect(workedMs({ ...update, started_at })).toBeUndefined();
  expect(workedMs(update)).toBeUndefined();
});
