// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words for lineage's open values. One this release does not know is shown as the server sent it.
import * as m from "#lib/i18n/gen/lineage.ts";
import { nameParts } from "#lib/catalog/objects.ts";
import { type LineageNode, type LineageUsedBy, type Near, nameOf } from "./lineage.ts";

const KINDS: Record<string, () => string> = {
  table: m.kindTable,
  view: m.kindView,
  metric_view: m.kindMetricView,
  materialized_view: m.kindMaterializedView,
  streaming_table: m.kindStreamingTable,
  volume: m.kindVolume,
};
const FROM: Record<string, () => string> = {
  engine: m.sourceEngine,
  pipeline: m.sourcePipeline,
  ingest: m.sourceIngest,
  view: m.sourceView,
  sync: m.sourceSync,
};

export const kindText = (kind: string): string => KINDS[kind]?.() ?? kind;
export const sourceText = (source: string): string => FROM[source]?.() ?? source;

export const branchText = (branch: string): string => m.branch({ name: branch.slice(0, 8) });
/** A node's name where it is read alone. A branch has the name of its main line, so it says which one it is. */
export const labelOf = (n: Pick<LineageNode, "id" | "name" | "branch_id">): string =>
  n.branch_id ? `${nameOf(n)} (${branchText(n.branch_id)})` : nameOf(n);

/** A name beside `than`'s: without its catalog where both are in the same one. */
export function shortName(n: Pick<LineageNode, "id" | "name" | "branch_id">, than: string): string {
  const parts = nameParts(n.name ?? "");
  if (parts.length < 3 || parts[0] !== nameParts(than)[0]) return labelOf(n);
  const name = parts.slice(1).join(".");
  return n.branch_id ? `${name} (${branchText(n.branch_id)})` : name;
}

/** What a neighbour is, and what is worth knowing of the way to it. */
export function nearText({ node, through_hidden }: Near): string {
  const what = [node.dropped && m.droppedSince(), through_hidden && m.hiddenBetween()].filter(Boolean).join(", ");
  return what ? m.kindAnd({ kind: kindText(node.kind), what }) : kindText(node.kind);
}

/** The views that could not be read, each by its name, and how many more there are; "" when all were. */
export function unreadText(
  { incomplete, incomplete_total }: LineageUsedBy["coverage"],
  of: string,
  table: boolean,
  locale: string,
): string {
  if (incomplete.length === 0) return "";
  const more = incomplete_total - incomplete.length;
  const names = incomplete.map((d) => shortName(d, of));
  if (more > 0) names.push(m.unreadMore({ count: more }));
  const said = { names: new Intl.ListFormat(locale).format(names) };
  return table ? m.unreadTable(said) : m.unreadView(said);
}
