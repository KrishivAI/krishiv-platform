<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A line of the catalog tree that holds a button ("Show more", "Retry"). A tree may own only rows, so the line is
     a row of its level: the arrow keys reach it and Enter presses its button (CatalogTree). While the tree has no
     row at all it is a plain group (CatalogTree), and the line a plain item. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { untrack } from "svelte";
  import { getTree } from "./treestate.svelte.ts";

  let {
    key,
    level,
    error = false,
    children,
  }: { key: string; level: number; error?: boolean; children: Snippet } = $props();

  const tree = getTree();
  $effect(() => {
    untrack(() => tree.notes++);
    return () => {
      tree.notes--;
    };
  });
</script>

{#if tree.rows > 0}
  <li
    class={["k-tree-note", error && "err"]}
    role="treeitem"
    aria-level={level}
    aria-selected={tree.active === key}
    tabindex={tree.active === key ? 0 : -1}
    data-key={key}
  >
    {@render children()}
  </li>
{:else}
  <li class={["k-tree-note", error && "err"]} role="none">{@render children()}</li>
{/if}
