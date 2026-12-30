// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job's settings in words, for the section beside its page.
import * as m from "#lib/i18n/gen/jobs.ts";
import type { TaskDef, Trigger } from "./model.ts";
import { repeatText } from "./schedule-text.ts";

/** "Every weekday, 06:00 UTC", a line for each schedule. */
export function startsText(triggers: readonly Trigger[], locale: string): string[] {
  if (triggers.length === 0) return [m.setByHand()];
  return triggers.map((t) =>
    t.kind === "cron" ? m.setSchedule({ repeat: repeatText(t.expression, locale), zone: t.time_zone }) : t.kind,
  );
}

/** What a schedule does when the run before it still goes on; none without a schedule, or for a newer release's word. */
export function overlapText(triggers: readonly Trigger[]): string | undefined {
  const cron = triggers.find((t) => t.kind === "cron");
  const words: Record<string, () => string> = {
    skip: m.setOverlapSkip,
    queue: m.setOverlapQueue,
    replace: m.setOverlapReplace,
  };
  return words[cron?.overlap ?? ""]?.();
}

export function retryText(tasks: readonly Pick<TaskDef, "retries">[]): string {
  const counts = new Set(tasks.map((t) => t.retries ?? 0));
  if (counts.size > 1) return m.setRetryVaries();
  const [count = 0] = counts;
  if (count === 0) return m.setRetryNone();
  return count === 1 ? m.setRetryOnce() : m.setRetryMany({ count });
}
