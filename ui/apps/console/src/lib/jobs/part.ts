// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The parts of the job editor: each step, by its place, and the settings of the job.
import { unclaimed, type JobFormValues, type Problems } from "./form.ts";

export type Part = number | "settings";

/** The field to go to in the part that is shown. */
export type Ask = { at: "problem" | "name" } | { at: "statement"; statement: number };

/** The part whose field shows the problem at this pointer. */
export function partOf(pointer: string): Part {
  const step = /^\/definition\/tasks\/(\d+)(\/|$)/.exec(pointer);
  return step ? Number(step[1]) : "settings";
}

/** The part to show for these problems: the shown one if it has one, else the first step with one, else the settings.
 * Nothing when no field shows any of them. */
export function partToFix(problems: Problems, values: JobFormValues, shown: Part): Part | undefined {
  const text = new Set(unclaimed(problems, values).map(([pointer]) => pointer)).add("/definition/tasks");
  const parts = Object.keys(problems).flatMap((p) => (text.has(p) ? [] : [partOf(p)]));
  if (parts.includes(shown)) return shown;
  const steps = parts.filter((p) => p !== "settings");
  return steps.length > 0 ? Math.min(...steps) : parts[0];
}
