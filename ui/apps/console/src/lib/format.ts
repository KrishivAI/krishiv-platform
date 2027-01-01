// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Durations and byte counts as the console shows them, apart from any page's messages so a list page that only
// shows a statement's figures loads a few hundred bytes instead of the SQL editor's catalog (U5 budget).
import * as m from "#lib/i18n/gen/units.ts";

/** A sentence's first letter in capitals, for words that stand alone; not for names. */
export const capital = (text: string, locale?: string): string =>
  text.charAt(0).toLocaleUpperCase(locale) + text.slice(1);

/** `850 ms`, `1.4 s`, `2 min 5 s`. */
export function durationText(ms: number, locale?: string): string {
  if (Math.round(ms) < 1000) return m.milliseconds({ value: Math.round(ms) });
  // Round first, then split: 59,960 ms is "1 min 0 s", never "60 s"; 119,600 ms is "2 min 0 s", never "1 min 60 s".
  const tenths = Math.round(ms / 100);
  if (tenths < 600)
    return m.seconds({ value: new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(tenths / 10) });
  const whole = Math.round(ms / 1000);
  return m.minutes({ minutes: Math.floor(whole / 60), seconds: whole % 60 });
}

/** The units of an amount of data, each 1,024 of the one before. */
export const BYTE_UNITS = ["bytes", "KiB", "MiB", "GiB", "TiB", "PiB"];

/** `312 MiB`: the bytes a statement read. */
export function dataBytes(n: number, locale?: string): string {
  let v = n;
  let u = 0;
  while (v >= 1024 && u < BYTE_UNITS.length - 1) {
    v /= 1024;
    u++;
  }
  return `${new Intl.NumberFormat(locale, { maximumFractionDigits: u === 0 ? 0 : 1 }).format(v)} ${BYTE_UNITS[u]}`;
}

const DISK_UNITS = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte", "petabyte"];

/** `215 GB`: room on a disk, or a file on it, in the units disks are sold in, each 1,000 of the one before. */
export function diskSize(n: number, locale?: string): string {
  let v = n;
  let u = 0;
  // Rounded before the unit is chosen: 999,960 bytes are "1 MB", never "1,000 kB".
  while (Math.round(v * 10) >= 10_000 && u < DISK_UNITS.length - 1) {
    v /= 1000;
    u++;
  }
  const unit = DISK_UNITS[u] ?? "byte";
  return new Intl.NumberFormat(locale, {
    style: "unit",
    unit,
    unitDisplay: u === 0 ? "long" : "short",
    maximumFractionDigits: v < 100 && u > 0 ? 1 : 0,
  }).format(v);
}
