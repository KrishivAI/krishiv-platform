<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One catalog tree row (WAI-ARIA treeitem): a click selects it and opens or closes a node, a double click or
     its Insert button inserts its name. The keyboard is handled once by the tree (treenav.ts). An open node renders its children in a group. -->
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
    children?: Snippet;
    onInsert: (text: string) => void;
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
</script>

<li
  role="treeitem"
  aria-level={level}
  aria-expanded={children === undefined ? undefined : open}
  aria-selected={tree.active === key}
  tabindex={tree.active === key ? 0 : -1}
  data-key={key}
  data-insert={insert}
>
  <!-- The treeitem's keys are on the tree (CatalogTree), so this click target needs none of its own. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    class="k-tree-item"
    onclick={() => {
      tree.active = key;
      if (children !== undefined) tree.toggle(key);
    }}
    ondblclick={() => onInsert(insert)}
  >
    {#if children === undefined}<span class="leaf"></span>{:else}<span class="chev"><Icon name="cr" small /></span>{/if}
    {#if icon}<Icon name={icon} small />{/if}
    <span class="nm" title={name}>{name}</span>
    {#if note}<span class="note" title={noteTitle}>{note}</span>{/if}
    {#if type}<span class="ty">{type}</span>{/if}
    {#if kind}<span class="ty ty--word">{kind}</span>{/if}
    {#if tree.active === key}
      <!-- For a pointer: the keyboard inserts with Enter on the row, so Tab does not stop here. -->
      <button
        type="button"
        class="k-btn k-btn--sm k-btn--ghost ins"
        tabindex="-1"
        aria-label={m.treeInsertLabel({ name })}
        onclick={(e) => {
          e.stopPropagation();
          onInsert(insert);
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
