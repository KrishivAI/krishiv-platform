// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The arithmetic of the charts: round steps for values and for time, and places on an axis. No DOM and no words.

export type Scale = { min: number; max: number; ticks: number[] };

/** A round step (1, 2 or 5 times a power of ten) that cuts `span` into about `count` parts. */
export function roundStep(span: number, count: number): number {
  if (!(span > 0)) return 1;
  const raw = span / Math.max(1, count);
  const power = 10 ** Math.floor(Math.log10(raw));
  const unit = raw / power;
  return (unit <= 1 ? 1 : unit <= 2 ? 2 : unit <= 5 ? 5 : 10) * power;
}

/**
 * The value axis: round ends around the values. It starts at zero unless the values lie far from it, where a line
 * from zero would show no shape; `zero` forces it (bars are read by their length).
 */
export function valueScale(values: readonly number[], count: number, zero = false): Scale {
  let min = Infinity;
  let max = -Infinity;
  for (const v of values) {
    if (v < min) min = v;
    if (v > max) max = v;
  }
  if (min > max) return { min: 0, max: 1, ticks: [0, 1] };
  if (zero || (min > 0 && min <= max / 2)) min = Math.min(0, min);
  if (zero || (max < 0 && max >= min / 2)) max = Math.max(0, max);
  if (min === max) {
    const room = Math.abs(min) / 2 || 1;
    min -= min > 0 ? Math.min(room, min) : room;
    max += room;
  }
  const step = roundStep(max - min, count);
  const first = Math.floor(min / step + 1e-9);
  const last = Math.ceil(max / step - 1e-9);
  // Rounded to the step's own decimals, not to a count of digits, which would merge ticks of large values.
  const digits = Math.min(100, Math.max(0, -Math.floor(Math.log10(step))));
  const ticks: number[] = [];
  // Multiples of the step, never a running sum, so that 0.1 + 0.2 does not become a tick. The counter is small and
  // bounded: past 2^53 an index plus one is the same index, and a tick repeats where the step is below the spacing.
  for (let k = 0; k <= Math.min(last - first, 1_000); k++) {
    const tick = Number(((first + k) * step).toFixed(digits));
    if (tick !== ticks.at(-1)) ticks.push(tick);
  }
  return { min: ticks[0] ?? min, max: ticks.at(-1) ?? max, ticks };
}

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
export const DAY = 24 * HOUR;
const STEPS = [1, 5, 10, 15, 30]
  .map((n) => n * MINUTE)
  .concat(
    [1, 2, 3, 6, 12].map((n) => n * HOUR),
    [1, 2, 7, 14].map((n) => n * DAY),
  );
const MONTHS = [1, 2, 3, 6, 12, 24, 60, 120];

/** Round times between `min` and `max`, at most about `count`; the times are read as UTC wall time. */
export function timeTicks(min: number, max: number, count: number): number[] {
  const span = max - min;
  if (!(span > 0)) return [min];
  const want = span / Math.max(1, count);
  const step = STEPS.find((s) => s >= want);
  const ticks: number[] = [];
  if (step !== undefined) {
    for (let t = Math.ceil(min / step) * step; t <= max; t += step) ticks.push(t);
  } else {
    const months = MONTHS.find((n) => n * 30 * DAY >= want) ?? 120 * Math.ceil(want / (3_600 * DAY));
    const start = new Date(min);
    let i = Math.ceil((start.getUTCFullYear() * 12 + start.getUTCMonth()) / months) * months;
    for (; Date.UTC(0, i) <= max + 2_000 * 366 * DAY; i += months) {
      const at = new Date(0).setUTCFullYear(Math.floor(i / 12), i % 12, 1);
      if (at > max) break;
      if (at >= min) ticks.push(at);
    }
  }
  return ticks.length === 0 ? [min] : ticks;
}

/** Where `value` lies between `from` and `to` when the axis runs from `min` to `max`. */
export function place(value: number, min: number, max: number, from: number, to: number): number {
  return max === min ? (from + to) / 2 : from + ((value - min) / (max - min)) * (to - from);
}

/** The index of the place nearest to `at`; the places rise. */
export function nearest(places: readonly number[], at: number): number {
  let lo = 0;
  let hi = places.length - 1;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if ((places[mid] ?? 0) <= at) lo = mid;
    else hi = mid;
  }
  return Math.abs((places[hi] ?? 0) - at) < Math.abs((places[lo] ?? 0) - at) ? hi : lo;
}

/** A line's path through its points; a missing value (null) breaks it, as nothing is known there. */
export function linePath(points: readonly { x: number; y: number | null }[]): string {
  let path = "";
  let pen = false;
  for (const p of points) {
    if (p.y !== null) path += `${pen ? "L" : "M"}${p.x.toFixed(1)} ${p.y.toFixed(1)}`;
    pen = p.y !== null;
  }
  return path;
}

/** A horizontal bar from `from` to `to`: square at the baseline, its data end rounded by 4 px (less on a short bar). */
export function barPath(from: number, to: number, y: number, thick: number): string {
  const r = Math.min(4, Math.abs(to - from), thick / 2);
  const s = Math.sign(to - from) * r;
  const n = (v: number) => v.toFixed(1);
  return `M${n(from)} ${n(y)}H${n(to - s)}Q${n(to)} ${n(y)} ${n(to)} ${n(y + r)}V${n(y + thick - r)}Q${n(to)} ${n(y + thick)} ${n(to - s)} ${n(y + thick)}H${n(from)}Z`;
}

/** An upright bar from the baseline `from` to `to` (both from the top), its data end rounded by up to 4 px. */
export function columnPath(from: number, to: number, x: number, thick: number): string {
  const r = Math.min(4, Math.abs(to - from), thick / 2);
  const s = Math.sign(to - from) * r;
  const n = (v: number) => v.toFixed(1);
  return `M${n(x)} ${n(from)}V${n(to - s)}Q${n(x)} ${n(to)} ${n(x + r)} ${n(to)}H${n(x + thick - r)}Q${n(x + thick)} ${n(to)} ${n(x + thick)} ${n(to - s)}V${n(from)}Z`;
}
