// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The Query page's profile: the plan as a tree with each operator's share of CPU time. Gold intensity means share
// of time and nothing else on the page, and every bar also prints its percentage, so the hottest row is found in
// greyscale too (WCAG 1.4.1).
import { planLines, type PlanNode } from "#lib/sql/model.ts";

import type { OperatorTime } from "./record.ts";

export type { OperatorTime };

export type ProfileRow = {
  id: number;
  name: string;
  depth: number;
  share: number | null;
  time_ms: number | null;
  rows: number | null;
  peak_memory_bytes: number | null;
};

/** The plan's tree with each node's time; with no plan, the profile alone, hottest first. */
export function profileRows(
  plan: readonly PlanNode[] | null | undefined,
  profile: readonly OperatorTime[],
): ProfileRow[] {
  const byId = new Map(profile.map((p) => [p.node_id, p]));
  const row = (id: number, name: string, depth: number): ProfileRow => {
    const p = byId.get(id);
    return {
      id,
      name,
      depth,
      share: p?.share ?? null,
      time_ms: p?.time_ms ?? null,
      rows: p?.rows ?? null,
      peak_memory_bytes: p?.peak_memory_bytes ?? null,
    };
  };
  if (plan && plan.length > 0)
    return planLines(plan)
      .filter((l) => !l.repeat)
      .map((l) => row(l.id, l.name, l.depth));
  return [...profile].sort((a, b) => b.share - a.share).map((p) => row(p.node_id, p.name, 0));
}

export function hottest(profile: readonly OperatorTime[]): OperatorTime | undefined {
  let best: OperatorTime | undefined;
  for (const p of profile) if (!best || p.share > best.share) best = p;
  return best;
}

/** The gold step (`--heat-0` to `--heat-4`) for a share: 0 for none, then four steps up to all of it. */
export function heat(share: number | null): 0 | 1 | 2 | 3 | 4 {
  if (share == null || share <= 0) return 0;
  if (share < 0.25) return 1;
  if (share < 0.5) return 2;
  if (share < 0.75) return 3;
  return 4;
}

/** `58%`, `9.6%`: a tenth below 10% so small shares are not all `0%`. */
export function shareText(share: number, locale?: string): string {
  return new Intl.NumberFormat(locale, {
    style: "percent",
    maximumFractionDigits: share < 0.1 ? 1 : 0,
  }).format(share);
}

/** The page's title: the record's title, else the text's first comment line, else the id. */
export function titleOf(q: { id: string; title?: string | null; text?: string | null }): string {
  if (q.title) return q.title;
  const first = (q.text ?? "")
    .split("\n")
    .map((l) => l.trim())
    .find((l) => l !== "");
  const comment = first?.startsWith("--") ? first.slice(2).trim() : "";
  return comment || q.id;
}
