// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the Monitoring page shows of a health answer: the word and tone of a state, the reason as a sentence, the
// counts in a fixed order. The server's lists are open, so a part, count, state or reason this console does not know
// is shown by its own name, never dropped. Pure functions, so every case is unit-tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import type { Tone } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/health.ts";

export type Health = components["schemas"]["HealthBody"];
export type Part = components["schemas"]["PartReport"];

/** How often the page reads again while it is visible. A stopped compute must show within a minute, and the server's
 * answer is up to 10 s old. */
export const POLL_MS = 30_000;

/** A state's word and badge tone. A part that could not be read is neither good nor bad: it has no colour. */
export function stateView(state: string): { word: string; tone: Tone } {
  switch (state) {
    case "ok":
      return { word: m.stateOk(), tone: "ok" };
    case "attention":
      return { word: m.stateAttention(), tone: "warn" };
    case "failing":
      return { word: m.stateFailing(), tone: "err" };
    case "unavailable":
      return { word: m.stateUnavailable(), tone: "plain" };
    default:
      return { word: state, tone: "plain" };
  }
}

/** The whole page in one sentence. `ok` with an unreadable part says so: the server leaves such a part out of the
 * overall state. */
export function overallText(h: Pick<Health, "state" | "parts">): string {
  const sentence = overall(h.state);
  const partial = h.state !== "unavailable" && h.parts.some((p) => p.state === "unavailable");
  return partial ? `${sentence} ${m.overallPartial()}` : sentence;
}

function overall(state: string): string {
  switch (state) {
    case "ok":
      return m.overallOk();
    case "attention":
      return m.overallAttention();
    case "failing":
      return m.overallFailing();
    case "unavailable":
      return m.overallUnavailable();
    default:
      return m.overallOther({ state });
  }
}

export function partName(part: string): string {
  switch (part) {
    case "computes":
      return m.partComputes();
    case "queries":
      return m.partQueries();
    default:
      return part;
  }
}

/** Why a part is in its state, with the count the reason is about when the server sent it. */
export function reasonText(p: Pick<Part, "reason" | "counts">): string | undefined {
  const about = (key: string, some: (v: { count: number }) => string, plain: () => string) => {
    const count = p.counts?.[key];
    return count ? some({ count }) : plain();
  };
  switch (p.reason) {
    case undefined:
    case null:
      return undefined;
    case "timeout":
      return m.reasonTimeout();
    case "error":
      return m.reasonError();
    case "diagnosis_behind":
      return about("undiagnosed", m.reasonDiagnosisBehind, m.reasonDiagnosisBehindPlain);
    case "failures":
      return about("not_own", m.reasonFailures, m.reasonFailuresPlain);
    case "compute_failed":
      return about("failed", m.reasonComputeFailed, m.reasonComputeFailedPlain);
    default:
      return m.reasonOther({ reason: p.reason });
  }
}

/** The known counts in the order they are read; the server's map has none. */
const COUNT_ORDER = ["running", "finished", "failed", "not_own", "undiagnosed", "cancelled", "stopped"];

function countName(key: string): string {
  switch (key) {
    case "running":
      return m.countRunning();
    case "stopped":
      return m.countStopped();
    case "failed":
      return m.countFailed();
    case "finished":
      return m.countFinished();
    case "cancelled":
      return m.countCancelled();
    case "not_own":
      return m.countNotOwn();
    case "undiagnosed":
      return m.countUndiagnosed();
    default:
      return key;
  }
}

/** A part's counts as names and numbers, the ones this console does not know last and by name. A part that could not
 * be read has none, whatever the answer holds: a zero there would be a lie. */
export function countRows(p: Pick<Part, "state" | "counts">): { key: string; name: string; count: number }[] {
  if (p.state === "unavailable") return [];
  const place = (key: string) => (COUNT_ORDER.includes(key) ? COUNT_ORDER.indexOf(key) : COUNT_ORDER.length);
  return Object.entries(p.counts ?? {})
    .sort(([a], [b]) => place(a) - place(b) || a.localeCompare(b))
    .map(([key, count]) => ({ key, name: countName(key), count }));
}

/** The time a part's counts are of; nothing for a count of now. */
export function windowText(window: string | null | undefined): string | undefined {
  if (!window) return undefined;
  return window === "PT24H" || window === "P1D" ? m.windowDay() : m.windowOther({ window });
}

/** Whether a windowed part read nothing at all: said in words beside its zeros. */
export function quiet(p: Pick<Part, "part" | "state" | "counts">): boolean {
  const counts = Object.values(p.counts ?? {});
  return p.part === "queries" && p.state !== "unavailable" && counts.length > 0 && counts.every((n) => n === 0);
}

/** `17:41:02`: the time of the server's check, in the person's time zone. */
export function clock(iso: string, locale?: string, timeZone?: string): string {
  const at = Date.parse(iso);
  if (!Number.isFinite(at)) return iso;
  return new Intl.DateTimeFormat(locale, {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    ...(timeZone ? { timeZone } : {}),
  }).format(at);
}
