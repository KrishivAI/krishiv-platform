// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { Job } from "./model.ts";
import { isFailing, jobIcon, jobLine } from "./row.ts";

const NOW = Date.parse("2026-11-27T10:00:00Z");
const NOT_ENDED = ["queued", "waiting", "running", "cancelling"];
const run = (state: string, i = 0) => ({
  id: `run_${i}`,
  state,
  queued_at: "2026-11-27T08:00:00Z",
  ended_at: NOT_ENDED.includes(state) ? null : "2026-11-27T08:01:00Z",
});
const job = (...states: string[]) =>
  ({
    last_ended_run: states.map(run).find((r) => r.ended_at !== null && r.state !== "skipped") ?? null,
    paused: false,
    managed_by: "console",
    recent_runs: states.map(run),
  }) as unknown as Job;

describe("a job as a row", () => {
  it("still fails while a run is under way or was skipped after the failed one, and says so", () => {
    for (const since of ["queued", "waiting", "running", "cancelling", "skipped"]) {
      const j = job(since, "timed_out", "succeeded");
      expect(isFailing(j), since).toBe(true);
      expect(jobIcon(j), since).toEqual({ icon: "err", tone: "err" });
      expect(jobLine(j, NOW, "en"), since).toMatch(/ · The last finished run failed$/);
    }
  });
  it("no longer fails once a run ended otherwise", () => {
    for (const since of ["succeeded", "cancelled"]) expect(isFailing(job(since, "failed")), since).toBe(false);
    expect(jobIcon(job("running", "succeeded", "failed"))).toEqual({ icon: "check" });
    expect(isFailing(job("running"))).toBe(false);
  });
  it("goes by the run that ended last, not by the one queued last", () => {
    // Queued before the others and ended after them.
    const later = (state: string) =>
      ({
        ...run(state, 9),
        queued_at: "2026-11-27T07:00:00Z",
        ended_at: "2026-11-27T09:00:00Z",
      }) as Job["last_ended_run"];
    const late: Job = { ...job("succeeded", "failed"), last_ended_run: later("failed") };
    expect(isFailing(late)).toBe(true);
    expect(jobLine(late, NOW, "en")).toMatch(/ · The last finished run failed$/);
    const good: Job = { ...job("failed", "succeeded"), last_ended_run: later("succeeded") };
    expect(isFailing(good)).toBe(false);
    expect(jobIcon(good)).toEqual({ icon: "check" });
  });
  it("names the failed run itself without saying it twice", () => {
    expect(jobLine(job("failed"), NOW, "en")).not.toMatch(/finished/);
  });
});
