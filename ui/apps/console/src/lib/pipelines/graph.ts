// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What reads what in a checked pipeline: its datasets, the tables they read from outside it, and the graph of both.
import type { GraphEdge, GraphNode } from "#lib/ui/flow/graph.ts";
import type { PipelinePlan, PlannedDataset } from "./model.ts";

/** A dataset, or without `dataset` a table that the pipeline reads and does not define. */
export type Member = {
  name: string;
  /** The last part of the name, or the whole name if another member ends the same. */
  title: string;
  dataset?: PlannedDataset;
  /** The names of the members it reads, each once. */
  reads: string[];
  readBy: string[];
};

/** The parts of a name; a part between backquotes may hold dots, and two backquotes in it stand for one. */
export function nameParts(name: string): string[] {
  const parts = name.match(/(?:`(?:[^`]|``)*`|[^.`])+/g) ?? [name];
  return parts.map((part) => (/^`.*`$/s.test(part) ? part.slice(1, -1).replaceAll("``", "`") : part));
}

/** Names are compared as the engine does: by part, upper and lower case the same. */
const keyOf = (name: string): string => JSON.stringify(nameParts(name).map((part) => part.toLowerCase()));

/** The datasets in the order of the plan, then the tables from outside in the order they are read. */
export function membersOf(plan: PipelinePlan): Member[] {
  const members = new Map<string, Member>();
  const add = (name: string, dataset?: PlannedDataset): Member => {
    const made: Member = { name, title: name, dataset, reads: [], readBy: [] };
    members.set(keyOf(name), made);
    return made;
  };
  for (const dataset of plan.datasets) add(dataset.name, dataset);
  for (const dataset of plan.datasets) {
    const reader = members.get(keyOf(dataset.name));
    for (const name of dataset.reads) {
      const read = members.get(keyOf(name)) ?? add(name);
      if (!reader || read === reader || reader.reads.includes(read.name)) continue;
      reader.reads.push(read.name);
      read.readBy.push(reader.name);
    }
  }
  const all = [...members.values()];
  const last = (member: Member): string => nameParts(member.name).at(-1) ?? member.name;
  const times = new Map<string, number>();
  for (const member of all) times.set(last(member), (times.get(last(member)) ?? 0) + 1);
  for (const member of all) if (times.get(last(member)) === 1) member.title = last(member);
  return all;
}

/** The cards and lines; `under` gives a card its second line. */
export function graphOf(
  members: readonly Member[],
  under: (member: Member) => string,
): { nodes: GraphNode[]; edges: GraphEdge[] } {
  return {
    nodes: members.map((member) => ({ id: member.name, title: member.title, under: under(member) })),
    edges: members.flatMap((member) => member.reads.map((from) => ({ from, to: member.name }))),
  };
}

/** The address below the catalog of a table that is there: one from outside, or a dataset that was deployed before. */
export function catalogPath({ name, dataset }: Member): string | undefined {
  if (dataset && (dataset.change === "added" || !["materialized_view", "streaming_table"].includes(dataset.kind)))
    return undefined;
  const parts = nameParts(name);
  return parts.length === 3 ? parts.map(encodeURIComponent).join("/") : undefined;
}
