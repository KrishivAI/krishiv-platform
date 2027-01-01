// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job as a row of a list: its icon and the one line about it. The Jobs list and the section beside a job share it.
import * as m from "#lib/i18n/gen/jobs.ts";
import type { IconName } from "#lib/ui/icons.ts";
import { isManaged } from "./managed.ts";
import { lastRun, runStateView, type Job } from "./model.ts";
import { atText } from "./when.ts";

/** The last run that ended failed or ran out of time, as the server's `failing=` asks: one that runs since, or was
 * skipped, does not make it good. The server says it (`last_ended_run`): of runs at the same time the one that ended last
 * counts, and the job's recent runs have no end times. */
export const isFailing = (job: Job): boolean =>
  !!job.last_ended_run && runStateView(job.last_ended_run.state).tone === "err";

export function jobIcon(job: Job): { icon: IconName; tone?: "err" } {
  if (job.paused) return { icon: "pause" };
  if (isFailing(job)) return { icon: "err", tone: "err" };
  return { icon: job.last_ended_run?.state === "succeeded" ? "check" : "jobs" };
}

/** A run in the list has its state and when it was queued, not when it ended nor why it failed. */
export function jobLine(job: Job, now: number, locale?: string): string {
  const last = lastRun(job);
  const parts = [
    job.paused ? m.paused() : "",
    last
      ? m.lineRun({ state: runStateView(last.state).word, time: atText(last.queued_at, now, locale) })
      : // A server that does not send the runs says nothing about whether there were any.
        job.recent_runs && !job.paused
        ? m.lineNew()
        : "",
    // The failed run is not the one named: the icon alone would not say it.
    isFailing(job) && !(last && runStateView(last.state).tone === "err") ? m.lastEndedFailed() : "",
    isManaged(job) ? m.managed() : "",
  ];
  return parts.filter(Boolean).join(" · ");
}
