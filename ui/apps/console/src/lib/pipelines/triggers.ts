// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What starts a pipeline besides a person, as the Schedule tab edits it. A kind that this console does not know is kept
// and sent back as it came.
import type { components } from "#lib/api/schema.gen.ts";
import type { TriggerValues } from "#lib/jobs/form.ts";

type Schemas = components["schemas"];
export type Trigger = Schemas["PipelineTrigger"];
export type TriggerState = Schemas["PipelineTriggerState"];

export const MAX_PIPELINE_TRIGGERS = 10;
export const MIN_LAG = 60;
export const MAX_LAG = 2_678_400;

/** Seconds in each unit, largest first. */
export const LAG_UNITS = { day: 86_400, hour: 3_600, minute: 60, second: 1 } as const;
export type LagUnit = keyof typeof LAG_UNITS;

export type Draft =
  | { kind: "cron"; values: TriggerValues }
  | { kind: "target_lag"; amount: string; unit: LagUnit }
  | { kind: "other"; trigger: TriggerState["trigger"] };

/** A target lag in the largest unit that says it in whole numbers. */
export function lagParts(seconds: number): { amount: number; unit: LagUnit } {
  const units = Object.keys(LAG_UNITS) as LagUnit[];
  const unit = units.find((u) => seconds % LAG_UNITS[u] === 0) ?? "second";
  return { amount: seconds / LAG_UNITS[unit], unit };
}

export function lagText(seconds: number, locale: string): string {
  const { amount, unit } = lagParts(seconds);
  return new Intl.NumberFormat(locale, { style: "unit", unit, unitDisplay: "long" }).format(amount);
}

export const lagSeconds = (amount: string, unit: LagUnit): number =>
  /^\d+$/.test(amount.trim()) ? Number(amount) * LAG_UNITS[unit] : NaN;

export const lagAllowed = (seconds: number): boolean => seconds >= MIN_LAG && seconds <= MAX_LAG;

export function draftOf(trigger: TriggerState["trigger"]): Draft {
  if (trigger.kind === "cron" && "expression" in trigger)
    return {
      kind: "cron",
      values: { expression: trigger.expression, timeZone: trigger.time_zone, overlap: "skip" },
    };
  if (trigger.kind === "target_lag" && "seconds" in trigger) {
    const { amount, unit } = lagParts(trigger.seconds);
    return { kind: "target_lag", amount: String(amount), unit };
  }
  return { kind: "other", trigger };
}

export function triggerOf(draft: Draft): Trigger {
  if (draft.kind === "cron")
    return { kind: "cron", expression: draft.values.expression.trim(), time_zone: draft.values.timeZone };
  if (draft.kind === "target_lag") return { kind: "target_lag", seconds: lagSeconds(draft.amount, draft.unit) };
  return draft.trigger as Trigger;
}

/** The first start to come of all triggers, and the zone its schedule is written in. */
export function nextRun(triggers: readonly TriggerState[]): { at: string; zone: string | undefined } | undefined {
  return triggers
    .flatMap(({ next_run_at: at, trigger }) =>
      at === undefined ? [] : [{ at, zone: "time_zone" in trigger ? trigger.time_zone : undefined }],
    )
    .sort((a, b) => Date.parse(a.at) - Date.parse(b.at))[0];
}

/** The server's problem with trigger `i` or a field of it: it names `triggers[2].expression`. */
export function problemAt(details: unknown, i: number, field?: string): string | undefined {
  if (!Array.isArray(details)) return undefined;
  const at = `triggers[${i}]${field === undefined ? "" : `.${field}`}`;
  for (const d of details as unknown[]) {
    if (typeof d !== "object" || d === null) continue;
    const { field: named, problem } = d as { field?: unknown; problem?: unknown };
    if (named === at && typeof problem === "string") return problem;
  }
  return undefined;
}
