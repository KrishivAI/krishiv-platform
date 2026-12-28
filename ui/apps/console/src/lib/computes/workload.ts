// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Workload tab's rows: the engine console's Workload page read through the platform. A group sits under its
// parent, a count at its limit is marked, and a counter the caller may not see (an ancestor row without Monitor)
// is a dash. Pure functions, so the tree and every limit are unit-tested without a page.
import type { components } from "#lib/api/schema.gen.ts";
import * as wm from "#lib/i18n/gen/computes-workload.ts";
import { bytes } from "./model";

export type ResourceGroup = components["schemas"]["ResourceGroup"];

/** How many ancestors each group has, so the table indents a group under its parent. The walk stops at a root, or
 * after as many steps as there are groups (a cycle in a bad answer cannot hang the page). */
export function depths(groups: readonly ResourceGroup[]): Map<string, number> {
  const parent = new Map(groups.map((g) => [g.group_id, g.parent_id || null]));
  const out = new Map<string, number>();
  for (const g of groups) {
    let d = 0;
    for (let p = parent.get(g.group_id) ?? null; p !== null && d < groups.length; p = parent.get(p) ?? null) d++;
    out.set(g.group_id, d);
  }
  return out;
}

/** A group's own name: its dotted path without its parent's. */
export function ownName(g: Pick<ResourceGroup, "group_id" | "parent_id">): string {
  return g.parent_id && g.group_id.startsWith(`${g.parent_id}.`)
    ? g.group_id.slice(g.parent_id.length + 1)
    : g.group_id;
}

/** `Fair, weight 2` or `By priority, 5`. */
export function policyText(g: Pick<ResourceGroup, "scheduling_policy" | "scheduling_weight" | "priority">): string {
  return g.scheduling_policy === "weighted_fair"
    ? wm.policyFair({ weight: g.scheduling_weight })
    : wm.policyPriority({ priority: g.priority });
}

/** Whether platformd sent a field as 2^53 − 1 because the engine's value is larger. */
export function isClamped(g: Pick<ResourceGroup, "clamped">, field: keyof ResourceGroup): boolean {
  return g.clamped?.includes(field) ?? false;
}

/** A value as written, or `… or more` when it was clamped. */
export function orMore(text: string, clamped: boolean): string {
  return clamped ? wm.roundedUp({ value: text }) : text;
}

/**
 * A count or size and its limit: `3 / 8`, the use alone with no limit, a dash when the caller may not see it.
 * `over` names a clamped use and limit, written `… or more`.
 */
export function usedOf(
  used: number | null | undefined,
  limit: number | null | undefined,
  fmt: (n: number) => string,
  over: readonly [boolean, boolean] = [false, false],
): string {
  if (used == null) return "—";
  const u = orMore(fmt(used), over[0]);
  return limit == null ? u : wm.usedOf({ used: u, limit: orMore(fmt(limit), over[1]) });
}

/** At its limit: nothing more of the group runs (or waits) until something ends. A queue limit of 0 is full at 0. */
export function atLimit(used: number | null | undefined, limit: number, queue = false): boolean {
  if (used == null) return false;
  return queue ? used >= limit : limit > 0 && used >= limit;
}

/** Bytes as the computes pages write them, with a dash for none. */
export function bytesOrDash(n: number | null | undefined, locale?: string): string {
  return n == null ? "—" : bytes(n, locale);
}
