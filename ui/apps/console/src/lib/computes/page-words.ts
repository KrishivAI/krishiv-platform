// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page of one compute, in words: its first line, its engine and limits, who is connected and what happened.
import type { components } from "#lib/api/schema.gen.ts";
import { durationText } from "#lib/format.ts";
import * as m from "#lib/i18n/gen/compute-page.ts";
import { clock, daysFrom, nameText } from "#lib/jobs/when.ts";
import { minutesText, type Compute, type ComputeSession } from "./model.ts";
import { computeLine } from "./rows.ts";

export type ComputeEvent = components["schemas"]["ComputeEvent"];

const GIB = 1024 ** 3;

/** The line under the name: "Running since 08:41, 1 query runs and 1 waits", "Stopped". */
export function pageLine(c: Compute, now: number, locale?: string): string {
  const since = Date.parse(c.running_since ?? "");
  if (c.state !== "running" || !Number.isFinite(since)) return computeLine(c, now, locale);
  const at = daysFrom(now, since) === 0 ? clock(since, locale) : nameText(c.running_since, now, locale);
  const line = m.runningSince({ at });
  const runs = c.running_queries ?? 0;
  const waits = c.queued_queries ?? 0;
  if (runs === 0) return waits > 0 ? m.onlyWaits({ line, count: waits }) : line;
  const busy = m.withRuns({ line, count: runs });
  return waits > 0 ? m.andWaits({ line: busy, count: waits }) : busy;
}

/** What the engine is set to: "Stable", "One version". */
export function settingText(setting: string): string {
  switch (setting) {
    case "stable":
      return m.stable();
    case "lts":
      return m.lts();
    case "preview":
      return m.preview();
    default:
      return m.oneVersion();
  }
}

/** "Stable, 0.4.0"; the version alone is left out while it is not known. */
export function engineText(c: Pick<Compute, "engine_setting" | "engine_version">): string {
  const setting = settingText(c.engine_setting);
  const version = c.engine_version ?? (setting === m.oneVersion() ? c.engine_setting : undefined);
  return version ? m.engineRuns({ setting, version }) : setting;
}

const number = (n: number, locale?: string) => new Intl.NumberFormat(locale, { maximumFractionDigits: 3 }).format(n);

/** The three limits: "8", "4 GB", "30 minutes", or the engine's own. */
export function limitTexts(limits: Compute["limits"], locale?: string) {
  const { concurrency, memory_per_query_bytes: memory, time_limit_seconds: seconds } = limits;
  const minutes = (seconds ?? 0) / 60;
  return {
    concurrency: concurrency == null ? m.ownLimit() : number(concurrency, locale),
    memoryGib: memory == null ? m.ownLimit() : m.gigabytes({ n: number(memory / GIB, locale) }),
    timeLimitMin:
      seconds == null
        ? m.ownLimit()
        : Number.isInteger(minutes)
          ? m.minutes({ count: minutes })
          : m.minutesPart({ n: number(minutes, locale) }),
  };
}

const PROGRAMS: Readonly<Record<string, () => string>> = {
  pyspark: () => "PySpark",
  jdbc: () => "JDBC",
  flight_sql: m.python,
  mcp: m.agent,
  job: m.sessionJob,
  console: m.sessionConsole,
};

/** "PySpark 4.0, idle for 4 min", "Job, running a query". */
export function sessionLine(s: ComputeSession, now: number): string {
  const program = s.principal.agent ? m.agent() : s.job_run_id ? m.sessionJob() : undefined;
  const client = program ?? (s.client_detail || (PROGRAMS[s.client]?.() ?? s.client));
  const since = Date.parse(s.idle_since ?? "");
  const state = s.running
    ? m.sessionRunning()
    : Number.isFinite(since)
      ? m.sessionIdle({ duration: minutesText(Math.max(0, Math.floor((now - since) / 60_000))) })
      : m.sessionOpen();
  return m.sessionLine({ client, state });
}

export type Happened = { id: number; text: string; at: string };

/** The server's words for an idle stop: "stopped after 1800 s with no query". */
const AFTER = /after (\d+) s\b/;

function idleStop(message: string): string {
  const seconds = Number(AFTER.exec(message)?.[1]);
  if (!(seconds > 0)) return m.stoppedIdleTime();
  const duration = seconds < 60 ? durationText(seconds * 1000) : minutesText(Math.round(seconds / 60), true);
  return m.stoppedIdle({ duration });
}

/** What of a compute's events matters to a person, newest first. Steps on the way (made, queued, starting, draining,
 *  ended) are left out, and so is who: the server records no person. */
export function happened(events: readonly ComputeEvent[]): Happened[] {
  const out: Happened[] = [];
  // The start of the member that an engine change moved to is part of that change.
  let moved = false;
  for (const e of [...events].sort((a, b) => b.seq - a.seq)) {
    const say = (text: string) => out.push({ id: e.seq, text, at: e.at });
    switch (e.reason) {
      case "MemberRunning":
        if (!moved) say(m.started());
        moved = false;
        break;
      case "Spec":
        say(m.stopped());
        break;
      case "IdleStop":
        say(idleStop(e.message));
        break;
      case "Quota":
        say(m.stoppedQuota());
        break;
      case "QueueEviction":
        say(m.stoppedQueue());
        break;
      case "CertificateUnavailable":
        say(m.stoppedCertificate());
        break;
      case "CrashLoop":
        say(m.stoppedFailures());
        break;
      case "MemberFailed":
        say(m.notStarted());
        break;
      case "MemberCrashed":
      case "compute.log_writer_lost":
        say(m.crashed());
        break;
      case "UpgradeSwitched":
        say(m.engineChanged());
        moved = true;
        break;
      case "UpgradeFailed":
        say(m.engineNotChanged());
        break;
      default: // a step on the way
    }
  }
  return out;
}
