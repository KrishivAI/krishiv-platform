// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Two people's changes to one dashboard as one document. What only one of them changed is taken from that one; where
// both changed the same thing, mine stays and is named, so that the person can look before the next save.
import { freeName, panelsOf, same, settled, variablesOf, type Raw } from "./edit.ts";

export type Clash = { kind: "setting" | "panel" | "variable"; name: string };
export type Merged = { doc: Raw; clashes: Clash[] };

/** Field by field; the names of those both changed, each its own way. */
function mergeFields(base: Raw, mine: Raw, theirs: Raw, skip: readonly string[] = []): { out: Raw; both: string[] } {
  const out: Record<string, unknown> = {};
  const both: string[] = [];
  for (const key of new Set([...Object.keys(mine), ...Object.keys(theirs)])) {
    if (skip.includes(key)) continue;
    const ours = !same(base[key], mine[key]);
    const other = !same(base[key], theirs[key]);
    const value = ours ? mine[key] : theirs[key];
    if (value !== undefined) out[key] = value;
    if (ours && other && !same(mine[key], theirs[key])) both.push(key);
  }
  return { out, both };
}

type Lists = { base: readonly Raw[]; mine: readonly Raw[]; theirs: readonly Raw[] };

/** The keys of `list` that all three have, in its order. */
const shared = (l: Lists, list: readonly Raw[], key: string): unknown[] =>
  list.map((i) => i[key]).filter((k) => [l.base, l.mine, l.theirs].every((one) => one.some((i) => i[key] === k)));

/** `out` in their order where only they put the items in another one; what they do not have comes after. */
function inOrder(l: Lists, out: readonly Raw[], key: string): Raw[] {
  const was = shared(l, l.base, key);
  if (!same(shared(l, l.mine, key), was) || same(shared(l, l.theirs, key), was)) return [...out];
  const theirs = l.theirs.map((i) => i[key]);
  const at = (i: Raw) => (theirs.includes(i[key]) ? theirs.indexOf(i[key]) : theirs.length);
  return out.toSorted((a, b) => at(a) - at(b));
}

/**
 * Item by item, by its key: in my order, then what only they added. With no `fresh`, an item both added under one key is
 * a clash that keeps mine: a filter's name is what panel SQL refers to, so it cannot be renamed here.
 */
function mergeItems(l: Lists, key: string, fresh?: (taken: readonly unknown[]) => string) {
  const find = (list: readonly Raw[], k: unknown) => list.find((i) => i[key] === k);
  const out: Raw[] = [];
  const both: Raw[] = [];
  const later: Raw[] = [];
  for (const item of l.mine) {
    const was = find(l.base, item[key]);
    const other = find(l.theirs, item[key]);
    if (was && other) {
      const merged = mergeFields(was, item, other);
      out.push(merged.out);
      if (merged.both.length > 0) both.push(merged.out);
    } else if (was) {
      // They removed it: gone, unless I changed it.
      if (!same(was, item)) {
        out.push(item);
        both.push(item);
      }
    } else if (other && !same(item, other)) {
      if (fresh) later.push(item);
      else {
        out.push(item);
        both.push(item);
      }
    } else out.push(item);
  }
  for (const item of l.theirs) {
    if (find(out, item[key])) continue;
    const was = find(l.base, item[key]);
    if (!was) out.push(item);
    else if (!find(l.mine, item[key]) && !same(was, item)) both.push(item);
  }
  // Both added one under the same name: theirs is saved and keeps it, mine gets another.
  if (fresh) for (const item of later) out.push({ ...item, [key]: fresh([...out, ...later].map((i) => i[key])) });
  return { out, both };
}

export function merge(base: Raw, mine: Raw, theirs: Raw): Merged {
  const settings = mergeFields(base, mine, theirs, ["panels", "variables"]);
  const panels = mergeItems({ base: panelsOf(base), mine: panelsOf(mine), theirs: panelsOf(theirs) }, "id", (taken) =>
    freeName("panel", taken),
  );
  // The filters stand in the order of the list; a panel's place is its grid.
  const lists = { base: variablesOf(base), mine: variablesOf(mine), theirs: variablesOf(theirs) };
  const variables = mergeItems(lists, "name");
  const name = (v: unknown) => (typeof v === "string" ? v : "");
  return {
    doc: settled({ ...settings.out, variables: inOrder(lists, variables.out, "name"), panels: panels.out }),
    clashes: [
      ...settings.both.map((key): Clash => ({ kind: "setting", name: key })),
      ...panels.both.map((p): Clash => ({ kind: "panel", name: name(p.title) || name(p.id) })),
      ...variables.both.map((v): Clash => ({ kind: "variable", name: name(v.label) || name(v.name) })),
    ],
  };
}
