// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job as a row of a list: its icon and the one line about it. The Jobs list and the section beside a job share it.
import * as m from "#lib/i18n/gen/jobs.ts";
import type { IconName } from "#lib/ui/icons.ts";
import { isManaged } from "./managed.ts";
import { lastRun, runStateView, type Job } from "./model.ts";
import { atText } from "./when.ts";

/** The last run failed or ran out of time: what the server's `failing=` asks for. */
export const isFailing = (job: Job): boolean => {
  const last = lastRun(job);
  return last !== undefined && runStateView(last.state).tone === "err";
};

export function jobIcon(job: Job): { icon: IconName; tone?: "err" } {
  if (job.paused) return { icon: "pause" };
  if (isFailing(job)) return { icon: "err", tone: "err" };
  return { icon: lastRun(job)?.state === "succeeded" ? "check" : "jobs" };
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
    isManaged(job) ? m.managed() : "",
  ];
  return parts.filter(Boolean).join(" · ");
}
