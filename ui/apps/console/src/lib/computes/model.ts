// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// What the computes pages show of a compute: the state's word and tone, the start refusal's sentence, which
// actions the caller has (hidden means absent), the size line and price, the idle stop. Pure functions, so every
// state and right is unit-tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/compute.ts";

export type Compute = components["schemas"]["Compute"];
export type ComputeState = components["schemas"]["ComputeState"];
export type StartRefusal = components["schemas"]["StartRefusal"];
export type ComputeSize = components["schemas"]["ComputeSize"];
export type ComputeSession = components["schemas"]["ComputeSession"];

export const STATES: readonly ComputeState[] = [
  "running",
  "starting",
  "queued",
  "upgrading",
  "stopping",
  "failed_restarting",
  "failed",
  "stopped",
  "unreachable",
];

export type Tone = "ok" | "info" | "warn" | "err" | "plain";

/** The word and badge tone of a page state; a busy state's badge is `live` (it moves). */
export function stateView(state: ComputeState): { word: string; tone: Tone; busy: boolean } {
  switch (state) {
    case "running":
      return { word: m.stateRunning(), tone: "ok", busy: false };
    case "starting":
      return { word: m.stateStarting(), tone: "info", busy: true };
    case "queued":
      return { word: m.stateQueued(), tone: "info", busy: true };
    case "upgrading":
      return { word: m.stateUpgrading(), tone: "info", busy: true };
    case "stopping":
      return { word: m.stateStopping(), tone: "plain", busy: true };
    case "failed_restarting":
      return { word: m.stateFailedRestarting(), tone: "warn", busy: true };
    case "failed":
      return { word: m.stateFailed(), tone: "err", busy: false };
    case "unreachable": // a registered compute only (CS3): its health check has no answer within 90 s
      return { word: m.stateUnreachable(), tone: "err", busy: false };
    default: // "stopped"
      return { word: m.stateStopped(), tone: "plain", busy: false };
  }
}

export type HealthReason = NonNullable<Compute["health_reason"]>;

/** Why a registered compute is `unreachable`, as a short phrase. */
export function healthText(reason: HealthReason): string {
  switch (reason) {
    case "dns":
      return m.healthDns();
    case "connection_refused":
      return m.healthConnectionRefused();
    case "timeout":
      return m.healthTimeout();
    case "tls_refused":
      return m.healthTlsRefused();
    case "bad_answer":
      return m.healthBadAnswer();
    default: // "not_checked"
      return m.healthNotChecked();
  }
}

/**
 * A member takes new sessions (the order of a view's answers): only then are sessions, workload and advice
 * read; any other state answers `409 KRISHIV_COMPUTE_NOT_RUNNING` and starts nothing.
 */
export function takesSessions(state: ComputeState): boolean {
  return state === "running" || state === "upgrading";
}

/** The tabs of the compute detail: Advisor needs `MANAGE` (the engine lists every principal's tables); a
 * `registered` compute has neither Workload nor Advisor (the platform reads none of its views). */
export function detailTabs(c: Pick<Compute, "privileges" | "backend"> | undefined): readonly DetailTab[] {
  const registered = c?.backend === "registered";
  const manage = c?.privileges.includes("MANAGE") ?? false;
  return DETAIL_TABS.filter(
    (t) => !(registered && (t === "workload" || t === "advisor")) && !(t === "advisor" && !manage),
  );
}

export type DetailTab = "overview" | "sessions" | "workload" | "advisor" | "events" | "settings";
export const DETAIL_TABS: readonly DetailTab[] = ["overview", "sessions", "workload", "advisor", "events", "settings"];

/** The badge's classes for a tone (`plain` is the bare badge). */
export function badgeClass(tone: Tone): string {
  return tone === "plain" ? "k-badge" : `k-badge k-badge--${tone}`;
}

/** The sentence for a refusal (the page shows the one it sends). */
export function refusalText(refusal: StartRefusal): string {
  switch (refusal) {
    case "plan":
      return m.refusalPlan();
    case "spending_cap":
      return m.refusalSpendingCap();
    case "quota":
      return m.refusalQuota();
    case "crash_loop":
      return m.refusalCrashLoop();
    case "certificate_unavailable":
      return m.refusalCertificateUnavailable();
    default: // "stopped_by_user"
      return m.refusalStoppedByUser();
  }
}

/** The rights computes section 10 asks for: start with `RUN`, stop, edit and delete with `MANAGE`. */
export function rights(c: Pick<Compute, "privileges">): { start: boolean; stop: boolean; manage: boolean } {
  const has = (p: string) => c.privileges.includes(p);
  return { start: has("RUN") || has("MANAGE"), stop: has("MANAGE"), manage: has("MANAGE") };
}

/**
 * The one lifecycle action a row offers, or none: Start on a stopped or failed compute (a `stopped_by_user`
 * refusal is lifted by Start itself, the others are not), Stop on one that runs or is on its way. A `registered`
 * compute is not ours to stop (`KRISHIV_COMPUTE_NOT_SUPPORTED_BY_BACKEND`).
 */
export function rowAction(
  c: Pick<Compute, "state" | "privileges" | "start_refusal" | "backend">,
): "start" | "stop" | null {
  const r = rights(c);
  if (c.state === "stopped" || c.state === "failed") {
    const blocked = c.start_refusal != null && c.start_refusal !== "stopped_by_user";
    return r.start && !blocked ? "start" : null;
  }
  if (c.state === "stopping") return null;
  if (c.backend === "registered") return null;
  return r.stop ? "stop" : null;
}

const GIB = 1024 ** 3;

/** `16 GiB`, `512 MiB`: memory in the unit people buy it in. */
export function bytes(n: number, locale?: string): string {
  const fmt = new Intl.NumberFormat(locale, { maximumFractionDigits: 1 });
  if (n >= GIB) return `${fmt.format(n / GIB)} GiB`;
  return `${fmt.format(n / 1024 ** 2)} MiB`;
}

/** `M, 16 vCPU, 64 GiB`, or the bare name when the size list no longer has it. */
export function sizeLine(name: string, sizes: readonly ComputeSize[] | undefined, locale?: string): string {
  const s = sizes?.find((z) => z.name === name);
  if (!s) return name;
  return m.sizeLine({ size: s.name, cpu: s.cpu, memory: bytes(s.memory_bytes, locale) });
}

/** `2 credits`, cloud only: null when the size has no price (open edition). */
export function price(size: ComputeSize | undefined): string | null {
  const c = size?.credits_per_hour;
  return c == null ? null : m.credits({ count: c });
}

/** A duration in minutes as people read it: `15 min`, `1 hour`, `2 hours`, `90 min`. */
export function minutesText(minutes: number, long = false): string {
  if (minutes >= 60 && minutes % 60 === 0) return m.hours({ count: minutes / 60 });
  return long ? m.minutesLong({ count: minutes }) : m.minutes({ count: minutes });
}

/** The list's "Stops when idle" cell: `in 22 min` while it runs with a deadline, `after 30 min`, or `Never`. */
export function idleCell(c: Pick<Compute, "idle_timeout" | "idle_stop_at" | "state">, now: number): string {
  if (c.idle_timeout == null) return m.idleNever();
  if (c.state === "running" && c.idle_stop_at) {
    const left = Math.max(1, Math.ceil((Date.parse(c.idle_stop_at) - now) / 60_000));
    return m.idleIn({ duration: minutesText(left) });
  }
  return m.idleAfter({ duration: minutesText(Math.round(c.idle_timeout / 60)) });
}

/** The idle stops the form offers (wireframe compute-edit: 15 min, 30 min default, 1 hour, never), in seconds. */
export const IDLE_CHOICES: readonly (number | null)[] = [900, 1800, 3600, null];
export const IDLE_DEFAULT = 1800;

/** `3 h 39 min`, `12 min`: how long since a time. */
export function since(iso: string, now: number): string {
  const total = Math.max(0, Math.floor((now - Date.parse(iso)) / 60_000));
  const h = Math.floor(total / 60);
  const min = total % 60;
  return h > 0 ? m.durationHm({ h, min }) : m.minutes({ count: min });
}
