// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A compute in the list and in its details, in words.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/computes-list.ts";
import { atText } from "#lib/jobs/when.ts";
import { minutesText, refusalText, stateView, type Compute, type ComputeSize } from "./model.ts";

const GB = 1024 ** 3;

/** Failures of a start; the others end a compute that ran. */
const AT_START: ReadonlySet<string> = new Set([
  "start_failed",
  "start_timeout",
  "quota",
  "queue_eviction",
  "local_users_exhausted",
  "KRISHIV_ROUTER_CERT_UNAVAILABLE",
]);

export const failedAtStart = (c: Pick<Compute, "last_failure">): boolean => AT_START.has(c.last_failure?.reason ?? "");

/** What a failure means, in one sentence; the server's own words are for support. */
export function whyText(reason: string | undefined): string {
  switch (reason) {
    case "start_failed":
      return m.whyStart();
    case "start_timeout":
      return m.whyTimeout();
    case "crashed":
      return m.whyCrashed();
    case "quota":
      return m.whyQuota();
    case "queue_eviction":
      return m.whyQueue();
    case "local_users_exhausted":
      return m.whyUsers();
    case "KRISHIV_ROUTER_CERT_UNAVAILABLE":
      return m.whyCertificate();
    default:
      return m.whyOther();
  }
}

/** What a start that is tried again waits for. Every port taken comes as an unreachable backend, with the word for it in
 * the server's own text. */
export function waitText(waits: NonNullable<Compute["start_waiting"]>): string {
  if (waits.message.includes("port_range_exhausted")) return m.whyUsers();
  if (waits.reason === "local_user_freeing") return m.waitsFreeing();
  return waits.reason === "backend_unavailable" ? m.waitsUnreachable() : m.waitsOther();
}

/** The line under the name. */
export function computeLine(
  c: Pick<Compute, "state" | "running_queries" | "queued_queries" | "start_refusal" | "last_failure" | "start_waiting">,
  now: number,
  locale?: string,
): string {
  const word = stateView(c.state).word;
  switch (c.state) {
    case "running": {
      const runs = c.running_queries ?? 0;
      const waits = c.queued_queries ?? 0;
      const line = runs > 0 ? m.runningQueries({ count: runs }) : m.running();
      return waits > 0 ? m.waiting({ line, count: waits }) : line;
    }
    case "starting":
      return c.start_waiting ? m.lineWith({ state: word, reason: waitText(c.start_waiting) }) : word;
    case "failed": {
      const at = atText(c.last_failure?.at, now, locale);
      if (!at) return word;
      return failedAtStart(c) ? m.didNotStart({ at }) : m.failedAt({ at });
    }
    case "failed_restarting":
      return c.last_failure ? m.lineWith({ state: word, reason: whyText(c.last_failure.reason) }) : word;
    case "stopped":
      // Stopped by a person says nothing more than "Stopped".
      return c.start_refusal && c.start_refusal !== "stopped_by_user"
        ? m.lineWith({ state: word, reason: refusalText(c.start_refusal) })
        : word;
    default:
      return word;
  }
}

export function tone(state: Compute["state"]): "err" | "warn" | undefined {
  if (state === "failed" || state === "unreachable") return "err";
  return state === "failed_restarting" ? "warn" : undefined;
}

const parts = (s: ComputeSize, locale?: string) => ({
  cores: m.cores({ count: s.cpu }),
  memory: m.gigabytes({ n: new Intl.NumberFormat(locale, { maximumFractionDigits: 1 }).format(s.memory_bytes / GB) }),
});

/** "S, 8 cores and 32 GB"; the bare name when the list of sizes no longer has it. */
export function sizeText(name: string, sizes: readonly ComputeSize[] | undefined, locale?: string): string {
  const s = sizes?.find((z) => z.name === name);
  return s ? m.sizeText({ size: s.name, ...parts(s, locale) }) : name;
}

/** Under a size to choose: "8 cores, 32 GB". */
export const sizeShort = (s: ComputeSize, locale?: string): string => m.sizeShort(parts(s, locale));

/** "30 minutes", "1 hour", "Never". */
export const idleText = (seconds: number | null): string =>
  seconds === null ? m.never() : minutesText(Math.round(seconds / 60), true);

const USES: ReadonlySet<string> = new Set(["USE", "RUN", "MANAGE"]);

/** The owner, then everybody whom a grant lets use it. */
export function users(of: Pick<components["schemas"]["ObjectGrants"], "items" | "owner">): string[] {
  const who = [
    ...(of.owner ? [of.owner] : []),
    ...of.items.filter((g) => USES.has(g.verb.toUpperCase())).map((g) => g.grantee),
  ];
  return [...new Set(who.map((p) => p.name || p.id))];
}
