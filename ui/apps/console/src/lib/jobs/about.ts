// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import * as m from "#lib/i18n/gen/jobs-backfill.ts";

const MINUTE_MS = 60_000;

/** A guessed time in whole minutes, or in whole hours from two hours on: more digits would claim more than a guess
 * knows. `takes` is a backfill not started yet, `left` one that runs. */
export function aboutText(ms: number, what: "takes" | "left"): string {
  const minutes = Math.max(1, Math.round(ms / MINUTE_MS));
  const hours = Math.round(minutes / 60);
  if (what === "takes") return minutes < 120 ? m.takesMinutes({ count: minutes }) : m.takesHours({ count: hours });
  return minutes < 120 ? m.leftMinutes({ count: minutes }) : m.leftHours({ count: hours });
}
