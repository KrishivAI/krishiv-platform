// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  attemptStateView,
  firstFailure,
  orderedAttempts,
  repairTasks,
  replaySplit,
  type TaskDef,
  waitReasonText,
  type Attempt,
  definitionText,
  firstFires,
  type JobFire,
  nextRun,
  principalText,
  jobFilterSearch,
  lastRun,
  parseJobFilters,
  recentLabel,
  recentRuns,
  RUN_STATES,
  runState,
  runStateView,
  runTook,
  triggerKindText,
  triggerText,
  type Job,
  type Run,
} from "./model.ts";

const job = (id: string, states: string[], extra: Partial<Job> = {}): Job => ({
  id,
  name: id,
  current_version: 1,
  definition: { tasks: [{ key: "t", kind: "sql" }] },
  paused: false,
  owner: { kind: "person", id: "usr_1" },
  run_as: { kind: "person", id: "usr_1" },
  managed_by: "console",
  created_at: "2026-12-01T00:00:00Z",
  updated_at: "2026-12-01T00:00:00Z",
  version: 1,
  recent_runs: states.map((state, i) => ({ id: `${id}-r${i}`, state, queued_at: "2026-12-11T10:00:00Z" })),
  ...extra,
});

describe("run states", () => {
  it("knows the server's states and reads a newer one as unknown", () => {
    for (const s of RUN_STATES) expect(runState(s)).toBe(s);
    expect(runState("awaiting_approval")).toBe("unknown");
    expect(runStateView("awaiting_approval")).toMatchObject({ word: "Unknown", tone: "plain", busy: false });
  });
  it("gives failed and timed out the error tone, and the live states busy", () => {
    expect(runStateView("failed").tone).toBe("err");
    expect(runStateView("timed_out")).toMatchObject({ word: "Timed out", tone: "err" });
    expect(RUN_STATES.filter((s) => runStateView(s).busy)).toEqual(["queued", "waiting", "running", "cancelling"]);
  });
});

describe("the list", () => {
  it("keeps the failing filter in the address", () => {
    expect(parseJobFilters(new URLSearchParams("failing=1"))).toEqual({ failing: true });
    expect(parseJobFilters(new URLSearchParams(""))).toEqual({ failing: false });
    expect(jobFilterSearch({ failing: true })).toBe("?failing=1");
    expect(jobFilterSearch({ failing: false })).toBe("");
  });
  it("names a principal by its name, else its id", () => {
    expect(principalText({ kind: "person", id: "usr_1", name: "Asha" })).toBe("Asha");
    expect(principalText({ kind: "service", id: "sp_2" })).toBe("sp_2");
  });
  it("takes each job's soonest fire and says its next run", () => {
    const fire = (job_id: string, fire_time: string): JobFire => ({
      job_id,
      job_name: job_id,
      trigger_id: "trg_1",
      time_zone: "UTC",
      overlap_policy: "skip",
      paused: false,
      dst: "none",
      fire_time,
      local_time: fire_time,
    });
    const first = firstFires([
      fire("a", "2026-12-14T02:00:00Z"),
      fire("b", "2026-12-14T03:00:00Z"),
      fire("a", "2026-12-15T02:00:00Z"),
    ]);
    expect(first.get("a")?.fire_time).toBe("2026-12-14T02:00:00Z");
    const cron = { triggers: [{ kind: "cron" as const, expression: "0 2 * * *", time_zone: "UTC" }] };
    const a = job("a", [], { definition: { tasks: [], ...cron } });
    expect(nextRun(a, first.get("a"), false)).toEqual({ kind: "at", at: "2026-12-14T02:00:00Z" });
    expect(nextRun(a, undefined, true)).toEqual({ kind: "far" });
    expect(nextRun(a, undefined, false)).toEqual({ kind: "unknown" });
    expect(nextRun({ ...a, paused: true }, first.get("a"), true)).toEqual({ kind: "none" });
    expect(nextRun(job("c", []), undefined, true)).toEqual({ kind: "none" });
  });
  it("shows at most 10 runs, newest first, and labels them in words", () => {
    const j = job("a", ["failed", ...Array<string>(11).fill("succeeded")]);
    expect(recentRuns(j)).toHaveLength(10);
    expect(lastRun(j)?.state).toBe("failed");
    expect(recentLabel(recentRuns(job("b", ["failed", "succeeded"])))).toBe(
      "Last 2 runs, newest first: Failed, Succeeded",
    );
  });
});

describe("job detail", () => {
  const r = (extra: Partial<Run>): Run => ({
    id: "run_1",
    job_id: "job_a",
    job_name: "a",
    job_version: 1,
    parameters: {},
    state: "running",
    trigger_kind: "cron",
    repair_pass: 0,
    queued_at: "2026-11-28T02:00:00Z",
    ...extra,
  });

  it("times a run from its start to its end, or to now while it moves", () => {
    const now = Date.parse("2026-11-28T02:10:00Z");
    expect(runTook(r({}), now)).toBeUndefined();
    expect(runTook(r({ started_at: "2026-11-28T02:01:00Z" }), now)).toBe(9 * 60_000);
    expect(runTook(r({ started_at: "2026-11-28T02:01:00Z", ended_at: "2026-11-28T02:05:30Z" }), now)).toBe(270_000);
    expect(runTook(r({ started_at: "later" }), now)).toBeUndefined();
  });

  it("names how a run started; a newer kind as sent", () => {
    expect(triggerKindText("cron")).toBe("Schedule");
    expect(triggerKindText("manual")).toBe("Manual");
    expect(triggerKindText("table_updated")).toBe("table_updated");
  });

  it("says a trigger in words with its overlap rule", () => {
    expect(triggerText({ kind: "cron", expression: "0 2 * * *", time_zone: "Asia/Kolkata", overlap: "skip" })).toBe(
      "Cron 0 2 * * * in Asia/Kolkata. A run still going at the next time skips that one.",
    );
    expect(triggerText({ kind: "cron", expression: "0 2 * * *", time_zone: "UTC" })).toBe("Cron 0 2 * * * in UTC.");
    expect(triggerText({ kind: "file_arrived" as "cron", expression: "", time_zone: "UTC" })).toBe("file_arrived");
  });

  it("shows the definition as two-space JSON", () => {
    expect(definitionText(job("a", []))).toBe(`${JSON.stringify(job("a", []).definition, null, 2)}\n`);
  });
});

const attempt = (task_key: string, attempt: number, state: string, extra: Partial<Attempt> = {}): Attempt => ({
  id: `att_${task_key}_${attempt}`,
  task_key,
  task_kind: "sql",
  repair_pass: 0,
  attempt,
  state,
  query_ids: [],
  ...extra,
});

describe("a run's attempts", () => {
  it("names the attempt-only states and reads the shared ones as a run's", () => {
    expect(attemptStateView("upstream_failed")).toMatchObject({ word: "Upstream failed", tone: "warn" });
    expect(attemptStateView("lost").tone).toBe("err");
    expect(attemptStateView("pending").busy).toBe(true);
    expect(attemptStateView("succeeded")).toMatchObject({ word: "Succeeded", tone: "ok" });
    expect(attemptStateView("paused_v9").word).toBe("Unknown");
  });
  it("says why a run waits, and shows a newer reason as sent", () => {
    expect(waitReasonText("overlap")).toBe("the previous run");
    expect(waitReasonText("new_reason")).toBe("new_reason");
  });
  it("lists the newest repair pass first, then by task and attempt", () => {
    const list = orderedAttempts([
      attempt("b", 1, "failed"),
      attempt("a", 2, "succeeded", { repair_pass: 1 }),
      attempt("a", 1, "failed"),
      attempt("a", 1, "succeeded", { repair_pass: 1 }),
    ]);
    expect(list.map((a) => `${a.repair_pass}${a.task_key}${a.attempt}`)).toEqual(["1a1", "1a2", "0a1", "0b1"]);
  });
  it("shows first the earliest task whose last attempt failed, never an upstream-failed one", () => {
    const a = [
      attempt("load", 1, "failed", { ended_at: "2026-12-11T10:01:00Z" }),
      attempt("load", 2, "failed", { ended_at: "2026-12-11T10:03:00Z", error_class: "DIVIDE_BY_ZERO" }),
      attempt("clean", 1, "timed_out", { ended_at: "2026-12-11T10:05:00Z" }),
      attempt("report", 1, "upstream_failed", { ended_at: "2026-12-11T10:00:00Z" }),
    ];
    expect(firstFailure(a)).toMatchObject({ task_key: "load", attempt: 2, error_class: "DIVIDE_BY_ZERO" });
    // A task that failed and then succeeded on a retry is no failure.
    expect(firstFailure([attempt("x", 1, "failed"), attempt("x", 2, "succeeded")])).toBeUndefined();
    // A repair pass that succeeded hides the failures of the pass before it.
    expect(firstFailure([attempt("x", 1, "failed"), attempt("x", 1, "succeeded", { repair_pass: 1 })])).toBeUndefined();
    expect(firstFailure([])).toBeUndefined();
  });
  const task = (key: string, ...after: string[]): TaskDef => ({ key, kind: "sql", after });
  it("repairs the tasks that did not succeed, those never started, and every task after them", () => {
    const tasks = [task("a"), task("b", "a"), task("c", "b"), task("d", "a"), task("new")];
    const ran = [
      attempt("a", 1, "failed"),
      attempt("a", 2, "succeeded"),
      attempt("b", 1, "failed"),
      attempt("c", 1, "succeeded"),
      attempt("d", 1, "excluded"),
    ];
    expect(repairTasks(tasks, ran)).toEqual([
      { key: "b", state: "failed" },
      { key: "c", state: "succeeded" },
      { key: "new", state: undefined },
    ]);
    // The newest pass a task ran in counts, also when another task has a newer one.
    const again = [...ran, attempt("b", 1, "succeeded", { repair_pass: 1 }), attempt("new", 1, "failed")];
    expect(repairTasks(tasks, again)).toEqual([{ key: "new", state: "failed" }]);
  });
  it("splits a replay into what runs, what keeps its result and what is left out", () => {
    const tasks = [task("a"), task("side"), task("b", "a"), task("other"), task("c", "b", "side")];
    expect(replaySplit(tasks, "b")).toEqual({ runs: ["b", "c"], keeps: ["a", "side"], rest: ["other"] });
    expect(replaySplit(tasks, "other")).toEqual({ runs: ["other"], keeps: [], rest: ["a", "side", "b", "c"] });
    expect(replaySplit(tasks, "gone").runs).toEqual([]);
  });
});
