<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One catalog tree row (WAI-ARIA treeitem): a click selects it and opens or closes a node, a double click or its
     Insert button inserts its name. In the explorer (`href` given) the name is a link to the row's page, the arrow
     opens the node, and the nodes above the page being shown open by themselves. The keyboard is handled once by the
     tree (treenav.ts). An open node renders its children in a group. -->
<script lang="ts">
  import { untrack, type Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/sql.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { IconName } from "#lib/ui/icons.ts";
  import { getTree } from "./treestate.svelte.ts";

  let {
    key,
    level,
    name,
    icon,
    insert,
    type,
    kind,
    note,
    noteTitle,
    path,
    href,
    callable = false,
    children,
    onInsert,
  }: {
    key: string;
    level: number;
    name: string;
    icon?: IconName;
    insert: string;
    /** A column's type, as SQL writes it. */
    type?: string;
    /** An object's kind, in words. */
    kind?: string;
    note?: string;
    /** The note as a sentence, on hover. */
    noteTitle?: string;
    /** The row's names from the catalog down, to find the page being shown. */
    path?: readonly string[];
    /** The row's page; the row is a link when given. */
    href?: string;
    /** The row is a function, which may share its name with a table. */
    callable?: boolean;
    children?: Snippet;
    onInsert?: (text: string) => void;
  } = $props();

  const tree = getTree();
  // Counted without reading (untrack), so the count is not a dependency of this effect.
  $effect(() => {
    untrack(() => tree.rows++);
    return () => {
      tree.rows--;
    };
  });
  const open = $derived(children !== undefined && tree.expanded.has(key));

  const onPath = $derived(
    href !== undefined && path !== undefined && tree.at !== undefined && path.every((p, i) => tree.at?.[i] === p),
  );
  const here = $derived(
    onPath && tree.at?.length === path?.length && (tree.kind === undefined || (tree.kind === "function") === callable),
  );
  // Opened once, when the page moves to or below this row: a node the reader closes afterwards stays closed.
  $effect(() => {
    if (onPath && children !== undefined) untrack(() => tree.expanded.add(key));
  });
  $effect(() => {
    if (here) tree.active = key;
  });
</script>

<li
  role="treeitem"
  aria-level={level}
  aria-expanded={children === undefined ? undefined : open}
  aria-selected={href === undefined ? tree.chosen === key : here}
  tabindex={tree.active === key ? 0 : -1}
  data-key={key}
  data-insert={insert}
  data-href={href}
>
  <!-- The treeitem's keys are on the tree (CatalogTree), so this click target needs none of its own. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    class="k-tree-item"
    onclick={(e) => {
      tree.active = tree.chosen = key;
      if (children !== undefined && !(e.target as Element).closest("a")) tree.toggle(key);
    }}
    ondblclick={href === undefined ? () => onInsert?.(insert) : undefined}
  >
    {#if children === undefined}<span class="leaf"></span>{:else}<span class="chev"><Icon name="cr" small /></span>{/if}
    {#if icon}<Icon name={icon} small />{/if}
    {#if href === undefined}
      <span class="nm" title={name}>{name}</span>
    {:else}
      <!-- Outside the Tab order: the tree has one stop, and Enter on the row opens the page. `href` comes from
           objects.ts, which resolves it. -->
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -->
      <a class="nm" {href} title={name} tabindex="-1" aria-current={here ? "page" : undefined}>{name}</a>
    {/if}
    {#if note}<span class="note" title={noteTitle}>{note}</span>{/if}
    {#if type}<span class="ty">{type}</span>{/if}
    {#if kind}<span class="ty ty--word">{kind}</span>{/if}
    {#if href === undefined && tree.chosen === key}
      <!-- For a pointer: the keyboard inserts with Enter on the row, so Tab does not stop here. -->
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost ins"
        tabindex="-1"
        aria-label={m.treeInsertLabel({ name })}
        onclick={(e) => {
          e.stopPropagation();
          onInsert?.(insert);
        }}
        ondblclick={(e) => e.stopPropagation()}
      >
        {m.treeInsert()}
      </button>
    {/if}
  </div>
  {#if open && children}
    <ul role="group">{@render children()}</ul>
  {/if}
</li>
