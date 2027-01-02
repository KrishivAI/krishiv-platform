<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The row above a list: the search field, then the filters. Under 768 px the search stays and the filters open below
     it with one button, which says how many of them are set.

       <FilterRow label={m.filtersLabel()} bind:search searchLabel={m.searchLabel()} set={state ? 1 : 0}>
         <label class="k-filter"><span>{m.state()}</span><select class="k-select" ...></select></label>
       </FilterRow>

     `k-filter` is one filter with its label; `k-chip` buttons and a checkbox in a `k-filter` fit too. A list with only
     a search has no children, and one with only filters has no `searchLabel`. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Icon from "./Icon.svelte";

  const id = $props.id();
  let {
    label,
    search = $bindable(""),
    searchLabel,
    placeholder,
    set = 0,
    phone = "button",
    children,
  }: {
    /** Names the group: "Filter queries". */
    label: string;
    search?: string;
    /** The search field's name; without it there is no search field. */
    searchLabel?: string;
    placeholder?: string;
    /** How many filters differ from what the list shows by itself. */
    set?: number;
    /** "set": a phone has the filters only while one is set, as by a link. */
    phone?: "button" | "set";
    children?: Snippet;
  } = $props();

  let open = $state(false);
</script>

<div class={["k-filters", phone === "set" && set === 0 && "k-filters--set"]} role="group" aria-label={label}>
  {#if searchLabel}
    <div class="k-input-icon">
      <Icon name="search" />
      <input
        class="k-input"
        type="search"
        autocomplete="off"
        spellcheck="false"
        aria-label={searchLabel}
        placeholder={placeholder ?? searchLabel}
        bind:value={search}
      />
    </div>
  {/if}
  {#if children}
    <button
      class="k-btn k-filters-btn"
      type="button"
      aria-expanded={open}
      aria-controls="{id}-more"
      onclick={() => (open = !open)}
    >
      {set > 0 ? f.filtersSet({ n: set }) : f.filters()}
      <Icon name="cd" small />
    </button>
    <div class="k-filters-more" class:open id="{id}-more">{@render children()}</div>
  {/if}
</div>
