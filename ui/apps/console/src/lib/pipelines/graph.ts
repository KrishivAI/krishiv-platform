// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What reads what in a checked pipeline: its datasets, the tables they read from outside it, and the graph of both.
import type { components } from "#lib/api/schema.gen.ts";
import { nameParts } from "#lib/catalog/objects.ts";
import type { GraphEdge, GraphNode } from "#lib/ui/flow/graph.ts";
import type { PlannedDataset } from "./model.ts";

type Reads = { name: string; reads: readonly string[] };

/** A dataset, or without `dataset` a table that the pipeline reads and does not define. */
export type Member<D extends Reads = PlannedDataset> = {
  name: string;
  /** The last part of the name, or the whole name if another member ends the same. */
  title: string;
  dataset?: D;
  /** The names of the members it reads, each once. */
  reads: string[];
  readBy: string[];
};

/** Names are compared as the engine does: by part, upper and lower case the same. */
const keyOf = (name: string): string => JSON.stringify(nameParts(name).map((part) => part.toLowerCase()));

/** The datasets in the order of the plan, then the tables from outside in the order they are read. */
export function membersOf<D extends Reads>(plan: { datasets: readonly D[] }): Member<D>[] {
  const members = new Map<string, Member<D>>();
  const add = (name: string, dataset?: D): Member<D> => {
    const made: Member<D> = { name, title: name, dataset, reads: [], readBy: [] };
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
  const last = (member: Member<D>): string => nameParts(member.name).at(-1) ?? member.name;
  const times = new Map<string, number>();
  for (const member of all) times.set(last(member), (times.get(last(member)) ?? 0) + 1);
  for (const member of all) if (times.get(last(member)) === 1) member.title = last(member);
  return all;
}

/** The cards and lines; `more` gives a card its second line, its state and its address. */
export function graphOf<D extends Reads>(
  members: readonly Member<D>[],
  more: (member: Member<D>) => Omit<GraphNode, "id" | "title">,
): { nodes: GraphNode[]; edges: GraphEdge[] } {
  return {
    nodes: members.map((member) => ({ id: member.name, title: member.title, ...more(member) })),
    edges: members.flatMap((member) => member.reads.map((from) => ({ from, to: member.name }))),
  };
}

/** The address below the catalog of a table that is there: one from outside, or a dataset that was deployed before. */
export function catalogPath({
  name,
  dataset,
}: {
  name: string;
  dataset?: { kind: string; change?: string };
}): string | undefined {
  if (dataset && (dataset.change === "added" || !["materialized_view", "streaming_table"].includes(dataset.kind)))
    return undefined;
  const parts = nameParts(name);
  return parts.length === 3 ? parts.map(encodeURIComponent).join("/") : undefined;
}

type Served = components["schemas"]["PipelineGraph"];
/** A dataset of the version that is deployed. */
export type Deployed = { name: string; kind: Served["datasets"][number]["kind"]; reads: string[] };

/** The members of the version that is deployed. */
export const deployedMembers = (graph: Served): Member<Deployed>[] =>
  membersOf({
    datasets: graph.datasets.map(({ name, kind, reads }) => ({ name, kind, reads: reads.map((read) => read.name) })),
  });

/** The member of this name, written in upper or lower case. */
export const memberNamed = <D extends Reads>(members: readonly Member<D>[], name: string): Member<D> | undefined =>
  members.find((member) => keyOf(member.name) === keyOf(name));
