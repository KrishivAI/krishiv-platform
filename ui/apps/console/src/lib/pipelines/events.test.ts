// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { detailOf, eventsOfRun, historyOf, reaches, whyOf, type PipelineEvent } from "./events.ts";

const event = (run: string, seq: number, over: Partial<PipelineEvent> = {}): PipelineEvent => ({
  id: `${run}-${seq}`,
  run,
  seq,
  at: `2026-11-28T10:00:${String(seq).padStart(2, "0")}Z`,
  kind: "dataset_state",
  source: "engine",
  detail: {},
  ...over,
});

describe("a run's events", () => {
  it("keeps only the events of that run", () => {
    expect(eventsOfRun([event("b", 1), event("a", 2), event("b", 0)], "b").map((e) => e.seq)).toEqual([1, 0]);
  });
  it("knows when the events read so far go back to the start of the run", () => {
    const events = [event("a", 30), event("a", 10)];
    expect(reaches(events, "2026-11-28T10:00:20Z")).toBe(true);
    expect(reaches(events, "2026-11-28T10:00:05Z")).toBe(false);
    expect(reaches([], "2026-11-28T10:00:05Z")).toBe(false);
  });
  it("reads a detail only when it is text", () => {
    expect(detailOf(event("a", 1, { detail: { state: "failed" } }), "state")).toBe("failed");
    expect(detailOf(event("a", 1, { detail: { state: 3 } as never }), "state")).toBeUndefined();
    expect(detailOf(event("a", 1), "reason")).toBeUndefined();
  });
});

it("tells why from the engine's words, its codes or the reason of a full refresh", () => {
  const why = (detail: object) => whyOf(event("a", 1, { detail: detail as never }));
  expect(why({ reasons: ["A", "B"], reason_text: "In words." })).toBe("In words.");
  expect(why({ reasons: ["A", 3, "B"] })).toBe("A, B");
  expect(why({ reasons: "A" })).toBeUndefined();
  expect(why({ reason: "first run" })).toBe("first run");
});

describe("a dataset's history", () => {
  it("has how and why the engine refreshed it, from the last event of the run", () => {
    const of = { dataset: "main.s.raw" };
    const events = [
      event("a", 2, { ...of, detail: { state: "completed", method: "full", reasons: ["A"] } }),
      event("a", 1, { ...of, detail: { state: "running" } }),
    ];
    expect(historyOf(events, "main.s.raw")).toEqual([
      { run: "a", at: "2026-11-28T10:00:02Z", state: "completed", method: "full", why: "A" },
    ]);
  });
  it("has the last state of each run, with the error and the reason for a full refresh", () => {
    const of = { dataset: "Main.S.Raw" };
    const events = [
      event("b", 3, { ...of, detail: { state: "failed", error_class: "DIVIDE_BY_ZERO" } }),
      event("b", 2, { ...of, detail: { state: "running" } }),
      event("b", 1, { dataset: "main.s.other", detail: { state: "completed" } }),
      event("a", 3, { ...of, detail: { state: "completed" } }),
      event("a", 2, { ...of, kind: "full_refresh", detail: { reason: "first run" } }),
    ];
    expect(historyOf(events, "main.s.raw")).toEqual([
      { run: "b", at: "2026-11-28T10:00:03Z", state: "failed", errorClass: "DIVIDE_BY_ZERO" },
      { run: "a", at: "2026-11-28T10:00:03Z", state: "completed", fullRefresh: "first run" },
    ]);
  });
});
