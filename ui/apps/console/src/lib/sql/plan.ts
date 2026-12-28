// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A plan as lines, for the SQL page's Plan tab and the Query page. A file of its own: the Query page takes it without
// the SQL page's messages.
import type { components } from "#lib/api/schema.gen.ts";

export type PlanNode = components["schemas"]["PlanNode"];

/**
 * The plan as indented lines, the root (the first node) at depth 0 and each input one deeper, in the order the
 * nodes name them. A node reached a second time (a shared input, or a cycle in a damaged record) is shown once, with
 * `repeat` set, and not walked again; ids that name no node are skipped.
 */
export function planLines(nodes: readonly PlanNode[]): { id: number; name: string; depth: number; repeat: boolean }[] {
  const byId = new Map(nodes.map((n) => [n.id, n]));
  const seen = new Set<number>();
  const out: { id: number; name: string; depth: number; repeat: boolean }[] = [];
  const root = nodes[0];
  if (!root) return out;
  const stack: { node: PlanNode; depth: number }[] = [{ node: root, depth: 0 }];
  while (stack.length > 0) {
    const top = stack.pop();
    if (!top) break;
    const { node, depth } = top;
    const repeat = seen.has(node.id);
    out.push({ id: node.id, name: node.name, depth, repeat });
    if (repeat) continue;
    seen.add(node.id);
    for (let i = node.children.length - 1; i >= 0; i--) {
      const child = byId.get(node.children[i] ?? -1);
      if (child) stack.push({ node: child, depth: depth + 1 });
    }
  }
  return out;
}
