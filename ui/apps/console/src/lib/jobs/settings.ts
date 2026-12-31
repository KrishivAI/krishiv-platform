// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A job's settings in words, for the section beside its page.
import * as m from "#lib/i18n/gen/jobs.ts";
import { runStateView, type TaskDef, type Trigger } from "./model.ts";
import { repeatText } from "./schedule-text.ts";
import { longText } from "./when.ts";

/** What the server sends for the two kinds of trigger the API's schema does not name. */
type EventTrigger = {
  kind: string;
  path?: string;
  glob?: string | null;
  min_interval_seconds?: number;
  job?: string;
  states?: readonly string[];
};

/** Every second of it: `longText` leaves those of more than an hour out. */
const everyText = (seconds: number, locale: string) =>
  seconds > 3600 && seconds % 60 !== 0
    ? new Intl.NumberFormat(locale, { style: "unit", unit: "second", unitDisplay: "long" }).format(seconds)
    : longText(seconds * 1000, locale);

/** "Every weekday, 06:00 UTC", a line for each trigger; an event's says which file or job, so that two can be told
 *  apart. */
export function startsText(triggers: readonly Trigger[], locale: string): string[] {
  if (triggers.length === 0) return [m.setByHand()];
  return triggers.map((t) => {
    if (t.kind === "cron") return m.setSchedule({ repeat: repeatText(t.expression, locale), zone: t.time_zone });
    const { kind, min_interval_seconds: least, path = "", glob, job = "", states = ["succeeded"] } = t as EventTrigger;
    if (kind === "file_arrived") {
      const file = glob ? m.setFileLike({ path, glob }) : m.setFile({ path });
      return least ? m.setFileEvery({ file, time: everyText(least, locale) }) : file;
    }
    // A newer release's kind is shown as sent.
    if (kind !== "job_finished") return kind;
    const words = states.map((state) => runStateView(state).word);
    return m.setJob({ job, states: new Intl.ListFormat(locale, { type: "disjunction" }).format(words) });
  });
}

/** What a schedule does when the run before it still goes on; none without a schedule, or for a newer release's word.
 * Each schedule has its own answer. */
export function overlapText(triggers: readonly Trigger[]): string | undefined {
  const answers = new Set(triggers.filter((t) => t.kind === "cron").map((t) => t.overlap ?? "skip"));
  if (answers.size > 1) return m.setOverlapVaries();
  const [answer = ""] = answers;
  const words: Record<string, () => string> = {
    skip: m.setOverlapSkip,
    queue: m.setOverlapQueue,
    replace: m.setOverlapReplace,
  };
  return words[answer]?.();
}

/** How often a failed step is tried again. One that runs for each item of a list has none of its own: what it runs for
 *  an item is tried again. A condition has none at all, so it does not count. */
export function retryText(tasks: readonly { kind?: string; retries?: TaskDef["retries"]; task?: unknown }[]): string {
  const counts = new Set(
    tasks
      .filter((t) => t.kind !== "condition")
      .map((t) => (t.task as { retries?: number } | null | undefined)?.retries ?? t.retries ?? 0),
  );
  if (counts.size > 1) return m.setRetryVaries();
  const [count = 0] = counts;
  if (count === 0) return m.setRetryNone();
  return count === 1 ? m.setRetryOnce() : m.setRetryMany({ count });
}
