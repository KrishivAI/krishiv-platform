// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Jobs pages' model: the words and badge tone
// of a run state (a newer release's state reads as `unknown`, TA4a.1), a job as a list row, and the list's one filter.
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/jobs.ts";

export type Job = components["schemas"]["Job"];
export type Run = components["schemas"]["Run"];
export type RunBrief = components["schemas"]["RunBrief"];

/** The run states the server sends, in its order. */
export const RUN_STATES = [
  "queued",
  "waiting",
  "running",
  "cancelling",
  "succeeded",
  "failed",
  "cancelled",
  "timed_out",
  "skipped",
] as const;
export type RunState = (typeof RUN_STATES)[number] | "unknown";

/** A state as sent, or `unknown` for one this console does not know. */
export function runState(text: string): RunState {
  return (RUN_STATES as readonly string[]).includes(text) ? (text as RunState) : "unknown";
}

/** The word and badge tone of a run state; `busy` when it still moves. */
export function runStateView(text: string): { state: RunState; word: string; tone: Tone; busy: boolean } {
  const state = runState(text);
  switch (state) {
    case "queued":
      return { state, word: m.stateQueued(), tone: "plain", busy: true };
    case "waiting":
      return { state, word: m.stateWaiting(), tone: "info", busy: true };
    case "running":
      return { state, word: m.stateRunning(), tone: "info", busy: true };
    case "cancelling":
      return { state, word: m.stateCancelling(), tone: "warn", busy: true };
    case "succeeded":
      return { state, word: m.stateSucceeded(), tone: "ok", busy: false };
    case "failed":
      return { state, word: m.stateFailed(), tone: "err", busy: false };
    case "timed_out":
      return { state, word: m.stateTimedOut(), tone: "err", busy: false };
    case "cancelled":
      return { state, word: m.stateCancelled(), tone: "plain", busy: false };
    case "skipped":
      return { state, word: m.stateSkipped(), tone: "plain", busy: false };
    default:
      return { state, word: m.stateUnknown(), tone: "plain", busy: false };
  }
}

/** The list's filters, in the address (U4): `q=` the start of a name, `failing=1`, `compute=` as a definition
 *  names it (`auto`, `shared:<name>`, `job:<size>`; "" for any), `mine=1` for the jobs the person owns. */
export type JobFilters = { q: string; failing: boolean; compute: string; mine: boolean };

export function parseJobFilters(params: Pick<URLSearchParams, "get">): JobFilters {
  return {
    q: (params.get("q") ?? "").trim(),
    failing: params.get("failing") === "1",
    compute: params.get("compute") ?? "",
    mine: params.get("mine") === "1",
  };
}

export function jobFilterSearch(f: JobFilters): string {
  const out = new URLSearchParams();
  if (f.q.trim()) out.set("q", f.q.trim());
  if (f.failing) out.set("failing", "1");
  if (f.compute) out.set("compute", f.compute);
  if (f.mine) out.set("mine", "1");
  const text = out.toString();
  return text ? `?${text}` : "";
}

/** A job's runs for the strip: at most 10, newest first, as the server sends them. */
export function recentRuns(job: Job): RunBrief[] {
  return (job.recent_runs ?? []).slice(0, 10);
}

/** A job's last run, the newest of its recent runs. */
export function lastRun(job: Job): RunBrief | undefined {
  return job.recent_runs?.[0];
}

/** The newest of a job's runs that ended, without the skipped ones: its state is the job's last result, as the server's
 *  `failing=` counts it. (The list has no end times: of two runs at once, the one queued later counts.) */
export function lastEnded(job: Job): RunBrief | undefined {
  return job.recent_runs?.find((r) => !runStateView(r.state).busy && r.state !== "skipped");
}

/** Who a principal is in words: its display name, else its id (the server sends no name yet). */
export function principalText(p: JobPrincipal): string {
  return p.name ?? p.id;
}

export type JobPrincipal = components["schemas"]["JobPrincipal"];
export type JobFire = components["schemas"]["JobFire"];

/** Each job's soonest fire in a fires list (`GET …/jobs/fires`, oldest first). */
export function firstFires(fires: readonly JobFire[]): Map<string, JobFire> {
  const first = new Map<string, JobFire>();
  for (const f of fires) if (!first.has(f.job_id)) first.set(f.job_id, f);
  return first;
}

/**
 * A job's next run as the pages say it: `none` when it is paused or has no schedule; `at` its soonest fire; `far` when
 * it has a schedule but no fire in the 31 days the server lists (`complete` fires only); `unknown` while the fires are
 * not read, or when the list stopped at a page before this job's first fire.
 */
export type NextRun = { kind: "none" } | { kind: "at"; at: string } | { kind: "far" } | { kind: "unknown" };

export function nextRun(job: Job, fire: JobFire | undefined, complete: boolean): NextRun {
  if (job.paused || !(job.definition.triggers ?? []).some((t) => t.kind === "cron")) return { kind: "none" };
  if (fire) return { kind: "at", at: fire.fire_time };
  return complete ? { kind: "far" } : { kind: "unknown" };
}

/** What starts a job that has no schedule. */
export function unscheduledText(triggers: readonly Trigger[]): string {
  const kinds = new Set<string>(triggers.map((t) => t.kind));
  if (kinds.size === 0) return m.noTriggers();
  if (kinds.size > 1) return m.leadOther();
  return kinds.has("file_arrived") ? m.leadFile() : m.leadJob();
}

/** How many of the jobs' triggers are not schedules: they have no fire to list ahead. */
export function otherTriggers(jobs: readonly Job[]): number {
  return jobs.reduce((n, j) => n + (j.definition.triggers ?? []).filter((t) => t.kind !== "cron").length, 0);
}

/** The strip's label for a screen reader: the states in words, newest first. */
export function recentLabel(runs: readonly RunBrief[]): string {
  return m.recentLabel({ count: runs.length, states: runs.map((r) => runStateView(r.state).word).join(", ") });
}

export type JobVersion = components["schemas"]["JobVersion"];
export type Trigger = components["schemas"]["TriggerDefinition"];
export type TaskDef = components["schemas"]["TaskDefinition"];

/** How a run started (`Run.trigger_kind`): a newer release's kind is shown as sent. */
export function triggerKindText(kind: string): string {
  if (kind === "cron") return m.triggerCron();
  if (kind === "backfill") return m.triggerBackfill();
  return kind === "manual" ? m.triggerManual() : kind;
}

/** A run's time from its start to its end (or to `now` while it moves); none before it starts. */
export function runTook(run: Run, now: number): number | undefined {
  if (!run.started_at) return undefined;
  const start = Date.parse(run.started_at);
  const end = run.ended_at ? Date.parse(run.ended_at) : now;
  return Number.isFinite(start) && Number.isFinite(end) ? Math.max(0, end - start) : undefined;
}

/** The definition as the Code tab shows it, copies and downloads it: two-space JSON. */
export function definitionText(job: Job): string {
  return `${JSON.stringify(job.definition, null, 2)}\n`;
}

export type Attempt = components["schemas"]["Attempt"];

/** The attempt states the server sends; a newer release's state reads as unknown. */
export const ATTEMPT_STATES = [
  "pending",
  "waiting",
  "running",
  "succeeded",
  "failed",
  "cancelled",
  "timed_out",
  "upstream_failed",
  "excluded",
  "lost",
] as const;

/** The word and badge tone of an attempt state; the states a run shares use the run's words. */
export function attemptStateView(text: string): { word: string; tone: Tone; busy: boolean } {
  switch (text) {
    case "pending":
      return { word: m.attemptPending(), tone: "plain", busy: true };
    case "upstream_failed":
      return { word: m.attemptUpstreamFailed(), tone: "plain", busy: false };
    case "excluded":
      return { word: m.attemptExcluded(), tone: "plain", busy: false };
    case "lost":
      return { word: m.attemptLost(), tone: "err", busy: false };
    default: {
      const v = runStateView(text);
      return { word: v.word, tone: v.tone, busy: v.busy };
    }
  }
}

/** Why a run waits (`Run.wait_reason`), as the end of "Waiting: …"; a newer release's reason is shown as sent. */
export function waitReasonText(reason: string): string {
  const words: Record<string, () => string> = {
    quota: m.waitQuota,
    machine: m.waitMachine,
    overlap: m.waitOverlap,
    concurrency: m.waitConcurrency,
    small_job_group_full: m.waitSmallJobGroupFull,
    compute_refused: m.waitComputeRefused,
    upstream: m.waitUpstream,
    approval: m.waitApproval,
    compute_unreachable: m.waitComputeUnreachable,
    dataset_held: m.waitDatasetHeld,
  };
  return words[reason]?.() ?? reason;
}

/**
 * The failure to show first ("failure first"): in the given repair pass, else the newest that has attempts, the last
 * attempt of the first task whose last attempt failed, timed out or was lost. An upstream-failed task is a
 * consequence, never the cause.
 */
export function firstFailure(
  attempts: readonly Attempt[],
  pass = Math.max(...attempts.map((a) => a.repair_pass)),
): Attempt | undefined {
  const last = new Map<string, Attempt>();
  for (const a of attempts) {
    if (a.repair_pass !== pass) continue;
    const seen = last.get(a.task_key);
    if (!seen || a.attempt > seen.attempt) last.set(a.task_key, a);
  }
  const failed = [...last.values()].filter((a) => ["failed", "timed_out", "lost"].includes(a.state));
  failed.sort((a, b) => (a.ended_at ?? "").localeCompare(b.ended_at ?? "") || a.task_key.localeCompare(b.task_key));
  return failed[0];
}
