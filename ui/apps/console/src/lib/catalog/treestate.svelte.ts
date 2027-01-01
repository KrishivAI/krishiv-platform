// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The catalog tree's shared state, given to every row through context: which nodes are open (a node's children are
// read the first time it opens) and which row holds the roving tabindex.
import { getContext, setContext } from "svelte";
import { SvelteSet } from "svelte/reactivity";

export class TreeState {
  /** Keys of the open nodes. */
  readonly expanded = new SvelteSet<string>();
  /** Key of the row that takes Tab focus; the first row when unset. */
  active = $state<string | undefined>(undefined);
  /** Key of the row a person went to, by a click or the arrows; none until then, so that no row stands out. */
  chosen = $state<string | undefined>(undefined);
  /** Rows on the page; a row counts itself while mounted, so the tree checks `active` again as levels load or close. */
  rows = $state(0);
  /** Lines with a button on the page (TreeNote): they take the tabindex too, so they are watched like rows. */
  notes = $state(0);

  /** The names of the page being shown, when the rows are links to pages (the explorer); unset in the SQL editor. */
  at = $state<readonly string[] | undefined>(undefined);
  /** The kind in the page's address: a table and a function may share a name. */
  kind = $state<string | undefined>(undefined);

  toggle(key: string): void {
    if (!this.expanded.delete(key)) this.expanded.add(key);
  }
}

const KEY = Symbol("catalog-tree");

export const setTree = (state: TreeState): TreeState => setContext(KEY, state);
export const getTree = (): TreeState => getContext<TreeState>(KEY);
