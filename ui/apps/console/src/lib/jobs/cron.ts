// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The schedule picker of the job form: its choices (hourly, daily, weekdays, weekly, monthly) as cron text, and a
// saved cron text read back into them. It only writes and recognises text; when a schedule fires is the server's
// answer alone (`FirePreview`). Text the choices cannot say exactly stays cron, unchanged.

export const REPEATS = ["hourly", "daily", "weekdays", "weekly", "monthly", "cron"] as const;
export type Repeat = (typeof REPEATS)[number];

export type Pick = {
  repeat: Repeat;
  /** 0 to 59. */
  minute: number;
  /** 0 to 23; unused by `hourly`. */
  hour: number;
  /** 0 (Sunday) to 6; `weekly` only. */
  weekday: number;
  /** 1 to 31; `monthly` only. A month without the day has no run. */
  day: number;
  /** The text itself; `cron` only. */
  expression: string;
};

const START: Omit<Pick, "repeat" | "expression"> = { minute: 0, hour: 2, weekday: 1, day: 1 };
const WEEKDAYS = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

function whole(text: string, min: number, max: number): number | undefined {
  if (!/^\d{1,2}$/.test(text)) return undefined;
  const n = Number(text);
  return n >= min && n <= max ? n : undefined;
}

function weekdayOf(text: string): number | undefined {
  const named = WEEKDAYS.indexOf(text.toLowerCase());
  if (named >= 0) return named;
  const n = whole(text, 0, 7);
  return n === 7 ? 0 : n;
}

/** The picker's reading of a cron text; `cron` when no other choice says exactly the same. */
export function pickOf(expression: string): Pick {
  const cron: Pick = { ...START, repeat: "cron", expression };
  const [m = "", h = "", dom = "", month = "", dow = "", ...more] = expression.trim().split(/\s+/);
  const minute = whole(m, 0, 59);
  if (minute === undefined || month !== "*" || more.length > 0) return cron;
  const at = { ...START, minute, expression };
  if (h === "*") return dom === "*" && dow === "*" ? { ...at, repeat: "hourly" } : cron;
  const hour = whole(h, 0, 23);
  if (hour === undefined) return cron;
  const timed = { ...at, hour };
  if (dom === "*") {
    if (dow === "*") return { ...timed, repeat: "daily" };
    if (/^(1|mon)-(5|fri)$/i.test(dow)) return { ...timed, repeat: "weekdays" };
    const weekday = weekdayOf(dow);
    return weekday === undefined ? cron : { ...timed, repeat: "weekly", weekday };
  }
  const day = whole(dom, 1, 31);
  return day !== undefined && dow === "*" ? { ...timed, repeat: "monthly", day } : cron;
}

/** The cron text of a pick. */
export function expressionOf(pick: Pick): string {
  const time = `${pick.minute} ${pick.hour}`;
  switch (pick.repeat) {
    case "hourly":
      return `${pick.minute} * * * *`;
    case "daily":
      return `${time} * * *`;
    case "weekdays":
      return `${time} * * 1-5`;
    case "weekly":
      return `${time} * * ${pick.weekday}`;
    case "monthly":
      return `${time} ${pick.day} * *`;
    default:
      return pick.expression;
  }
}

/** The pick after another repeat is chosen: the time stays, and cron starts from the text so far. */
export function repeatAs(pick: Pick, repeat: Repeat): Pick {
  return { ...pick, repeat, expression: expressionOf(pick) };
}

/** The value of a time input, `HH:MM`. */
export function timeOf(pick: Pick): string {
  return `${String(pick.hour).padStart(2, "0")}:${String(pick.minute).padStart(2, "0")}`;
}

/** The pick at a time input's value; unchanged while the input is empty or half written. */
export function atTime(pick: Pick, value: string): Pick {
  const [, h = "", m = ""] = /^(\d{2}):(\d{2})/.exec(value) ?? [];
  const hour = whole(h, 0, 23);
  const minute = whole(m, 0, 59);
  return hour === undefined || minute === undefined ? pick : { ...pick, hour, minute };
}
