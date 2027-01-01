// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The small line under a cell: its kind and how its last run went, "SQL, 0.6 s" or "Python, running for 1 s". No DOM.
import { durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/notebook.ts";
import type { CellRun } from "./pykernel.svelte.ts";
import type { SqlRun } from "./sqlcell.ts";
import type { StoredSql } from "./sqlstore.ts";

const line = (kind: string, state: string | undefined) => (state === undefined ? kind : m.lineState({ kind, state }));

/** Whole seconds, so that the line does not change size at each step; nothing in the first one. */
function runningFor(ms: number, locale?: string): string {
  const seconds = Math.floor(ms / 1000);
  return seconds < 1 ? m.running() : m.runningFor({ time: durationText(seconds * 1000, locale) });
}

const took = (ms: number | undefined, locale?: string) =>
  ms === undefined || ms < 1 ? m.cellDone() : durationText(ms, locale);

/** A SQL cell's line: this page's run (`started` by the page's clock), else the result an earlier visit stored. */
export function sqlLine(
  run: (SqlRun & { started?: number }) | undefined,
  stored: StoredSql | undefined,
  now: number,
  locale?: string,
): string {
  return line(m.kindSql(), run ? sqlState(run, now, locale) : storedState(stored));
}

function sqlState(run: SqlRun & { started?: number }, now: number, locale?: string): string {
  const s = run.statement;
  if (!s) return run.error === undefined ? m.submitting() : m.failed();
  switch (s.state) {
    case "pending":
      return m.queued({ compute: s.compute });
    case "running":
      return runningFor(run.started === undefined ? (s.elapsed_ms ?? 0) : now - run.started, locale);
    case "succeeded":
      return took(s.elapsed_ms, locale);
    case "cancelled":
      return m.cancelled();
    default:
      return m.failed();
  }
}

function storedState(stored: StoredSql | undefined): string | undefined {
  if (!stored) return undefined;
  if (stored.cancelled) return m.cancelled();
  return stored.error ? m.failed() : m.ranEarlier();
}

/** A Python cell's line. `ended`: how the run whose output it shows ended, when not well; it may be an earlier visit's. */
export function pythonLine(
  run: CellRun | undefined,
  ended: "stopped" | "failed" | undefined,
  now: number,
  locale?: string,
): string {
  if (run) return line(m.kindPython(), pythonState(run, ended === "stopped", now, locale));
  return line(m.kindPython(), ended && (ended === "stopped" ? m.cancelled() : m.failed()));
}

function pythonState(run: CellRun, interrupted: boolean, now: number, locale?: string): string {
  switch (run.state) {
    case "waiting":
      return m.cellWaiting();
    case "running":
      return runningFor(run.started === undefined ? 0 : now - run.started, locale);
    case "ok":
      return took(run.ms, locale);
    case "error":
      return interrupted ? m.cancelled() : m.failed();
    case "aborted":
      return m.cellAborted();
    default:
      return m.cellUnknownLine();
  }
}
