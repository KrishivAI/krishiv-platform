// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The times of a run's timeline: its length, and a few round marks on its axis.
import * as m from "#lib/i18n/gen/flow.ts";
import type { State } from "./state.ts";

/** One attempt. `to` is missing while it runs. Times in milliseconds. */
export type Bar = { from: number; to?: number; title: string; state: State };
export type TimelineRow = {
  id: string;
  title: string;
  href?: string;
  state: State;
  /** A few words after the state, such as "2 attempts". */
  note?: string;
  bars: readonly Bar[];
};

const [S, MIN, H, D] = [1000, 60_000, 3_600_000, 86_400_000];
const STEPS = [
  ...[1, 2, 5, 10, 15, 30].map((n) => n * S),
  ...[1, 2, 5, 10, 15, 30].map((n) => n * MIN),
  ...[1, 2, 3, 6, 12].map((n) => n * H),
  ...[1, 2, 7].map((n) => n * D),
];

/** Marks from the start on, at most 6; one near the end is left out, where its text would leave the box. */
export function ticks(length: number): number[] {
  const step = STEPS.find((s) => length / s <= 5) ?? Math.ceil(length / (35 * D)) * 7 * D;
  const out = [0];
  for (let at = step; at <= length * 0.88; at += step) out.push(at);
  return out;
}

/** `30 s`, `1 h 30 min`, `2 d`: the time since the start, for a round mark. */
export function elapsed(ms: number): string {
  const parts = [
    [Math.floor(ms / D), m.days],
    [Math.floor((ms % D) / H), m.hours],
    [Math.floor((ms % H) / MIN), m.minutes],
    [Math.floor((ms % MIN) / S), m.seconds],
  ] as const;
  const text = parts.filter(([n]) => n > 0).map(([value, word]) => word({ value }));
  return text.length > 0 ? text.join(" ") : m.seconds({ value: 0 });
}

/** The first start and the last end of the bars; an attempt still running lasts until `now`. */
export function spanOf(bars: readonly Bar[], now: number): { from: number; to: number } | undefined {
  if (bars.length === 0) return undefined;
  let [from, to] = [Infinity, -Infinity];
  for (const bar of bars) {
    from = Math.min(from, bar.from);
    to = Math.max(to, bar.from, bar.to ?? now);
  }
  return { from, to };
}
