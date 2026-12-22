// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { aboutText } from "./about.ts";
import {
  appendingTasks,
  askOf,
  isOpen,
  lastWeek,
  orderRuns,
  problemsOf,
  progressOf,
  rangeOf,
  stepText,
  timeLeft,
  zoneOf,
  type Backfill,
  type Typed,
} from "./backfill.ts";
import type { Job, Run } from "./model.ts";

const typed = (extra: Partial<Typed> = {}): Typed => ({
  from: "2026-11-01",
  to: "2026-11-25",
  every: "day",
  atOnce: 2,
  skip: true,
  ...extra,
});
const backfill = (state: string, runs: Partial<Backfill["runs"]> = {}): Backfill => ({
  id: "bf_1",
  job_id: "job_1",
  state,
  start: "2026-10-31T18:30:00Z",
  end: "2026-11-25T18:30:00Z",
  step: "1d",
  time_zone: "Asia/Kolkata",
  max_concurrency: 2,
  skip_succeeded: true,
  succeeded_steps: 3,
  runs: { queued: 0, running: 0, succeeded: 0, failed: 0, cancelled: 0, ...runs },
  created_at: "2026-11-28T17:00:00Z",
  started_at: "2026-11-28T17:00:00Z",
  operation_id: "op_1",
});
const job = (tasks: { key: string; statements?: string[] }[], triggers: unknown[] = []) =>
  ({ definition: { tasks: tasks.map((t) => ({ kind: "sql", ...t })), triggers } }) as unknown as Job;

describe("a backfill's range", () => {
  it("includes both days, and ends where the next day starts in the job's zone", () => {
    expect(askOf(typed(), "Asia/Kolkata")).toEqual({
      start: "2026-10-31T18:30:00Z",
      end: "2026-11-25T18:30:00Z",
      step: "1d",
      max_concurrency: 2,
      skip_succeeded: true,
    });
    const one = askOf(typed({ to: "2026-11-01", every: "week" }), "UTC");
    expect([one?.start, one?.end, one?.step]).toEqual(["2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z", "7d"]);
  });
  it("follows the clock changes of the zone", () => {
    // Berlin leaves summer time on 25 October 2026: that day has 25 hours.
    const change = askOf(typed({ from: "2026-10-25", to: "2026-10-25" }), "Europe/Berlin");
    expect([change?.start, change?.end]).toEqual(["2026-10-24T22:00:00Z", "2026-10-25T23:00:00Z"]);
  });
  it("opens on the seven days that ended yesterday where the job runs", () => {
    // 28 November 20:00 UTC is already the 29th in Kolkata.
    const now = Date.parse("2026-11-28T20:00:00Z");
    expect(lastWeek(now, "Asia/Kolkata")).toEqual({ from: "2026-11-22", to: "2026-11-28" });
    expect(lastWeek(now, "UTC")).toEqual({ from: "2026-11-21", to: "2026-11-27" });
  });
  it("is not asked for while a field is wrong", () => {
    expect(problemsOf(typed({ from: "" }))).toEqual({ dates: "missing" });
    expect(problemsOf(typed({ to: "2026-10-31" }))).toEqual({ dates: "order" });
    for (const atOnce of [0, 51, 1.5, null, undefined]) expect(problemsOf(typed({ atOnce }))).toEqual({ atOnce: true });
    expect(problemsOf(typed())).toEqual({});
    expect(askOf(typed({ atOnce: null }), "UTC")).toBeUndefined();
  });
  it("counts days in the first schedule's zone, else UTC", () => {
    expect(zoneOf(job([], [{ kind: "file" }, { kind: "cron", time_zone: "Asia/Kolkata" }]))).toBe("Asia/Kolkata");
    expect(zoneOf(job([]))).toBe("UTC");
  });
  it("is written as its first and last day", () => {
    expect(rangeOf(backfill("running"), "en-GB")).toEqual({ from: "1 Nov 2026", to: "25 Nov 2026" });
    expect(stepText("2026-11-01T03:30:00Z", "1h", "Asia/Kolkata", "en-GB")).toBe("1 Nov 2026, 09:00");
  });
});

describe("tasks that add rows", () => {
  it("are the ones with a plain INSERT INTO", () => {
    const tasks = [
      { key: "adds", statements: ["SELECT 1", "insert\n into t SELECT 1"] },
      { key: "overwrites", statements: ["INSERT OVERWRITE t SELECT 1"] },
      { key: "replaces", statements: ["INSERT INTO t REPLACE WHERE d = 1 SELECT 1"] },
      { key: "remarks", statements: ["-- not insert into\nSELECT 1 /* insert into t */"] },
      { key: "python" },
    ];
    expect(appendingTasks(job(tasks))).toEqual(["adds"]);
  });
  it("reads neither quoted text nor comments as statements", () => {
    const tasks = [
      { key: "says", statements: ["SELECT 'insert into t' AS a, \"insert into u\" AS b"] },
      { key: "names", statements: ["SELECT * FROM `insert into`"] },
      { key: "escapes", statements: ["SELECT 'it\\'s insert into t'"] },
      { key: "adds", statements: ["INSERT INTO t SELECT 'replace where x' AS a"] },
      { key: "dashes", statements: ["SELECT '--'; INSERT INTO t SELECT 1"] },
      { key: "quote", statements: ["-- it's daily\nINSERT INTO t SELECT 1 -- it's done"] },
    ];
    expect(appendingTasks(job(tasks))).toEqual(["adds", "dashes", "quote"]);
  });
});

describe("a backfill's progress", () => {
  it("counts the runs that are over", () => {
    const b = backfill("running", { queued: 10, running: 2, succeeded: 8, failed: 1, cancelled: 1 });
    expect(progressOf(b)).toEqual({ over: 10, total: 22 });
  });
  it("is open until it stopped or finished", () => {
    const open = ["creating", "running", "stopping", "stopped", "finished", "unknown"].filter((s) =>
      isOpen(backfill(s)),
    );
    expect(open).toEqual(["creating", "running", "stopping"]);
  });
  it("guesses the time left from the pace so far, once a run has finished", () => {
    const now = Date.parse("2026-11-28T17:20:00Z");
    expect(timeLeft(backfill("running", { queued: 10, running: 2, succeeded: 9, failed: 1 }), now)).toBe(24 * 60_000);
    expect(timeLeft(backfill("running", { queued: 10, running: 2 }), now)).toBeUndefined();
    expect(timeLeft(backfill("stopping", { running: 2, succeeded: 9 }), now)).toBeUndefined();
  });
  it("says a guess in minutes, then in hours", () => {
    expect(aboutText(5_000, "left")).toBe("About 1 minute left.");
    expect(aboutText(24.6 * 60_000, "takes")).toBe("Takes about 25 minutes.");
    expect(aboutText(170 * 60_000, "takes")).toBe("Takes about 3 hours.");
  });
  it("lists failed runs, then running ones, then the rest, each once and at most 20", () => {
    const run = (id: string, state: string) => ({ id, state }) as Run;
    const runs = [
      run("a", "queued"),
      run("b", "running"),
      run("c", "timed_out"),
      run("b", "running"),
      run("d", "failed"),
    ];
    expect(orderRuns(runs).map((r) => r.id)).toEqual(["c", "d", "b", "a"]);
    expect(orderRuns(Array.from({ length: 30 }, (_, i) => run(`r${i}`, "queued")))).toHaveLength(20);
  });
});
