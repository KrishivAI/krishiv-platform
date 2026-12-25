<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The tabs of an object's page, under its facts: links in one row that scrolls sideways when it is narrow, the open
     one always in view. The open tab is in the address (`?tab=`); the page reads it with `openTab`. List only the tabs
     the API can fill.

       const ids = ["runs", "tasks"] as const;
       const tab = $derived(openTab(page.url, ids));
       <Tabs label={m.views()} tabs={[{ id: "runs", label: m.runs(), count: 12 }, …]} current={tab} /> -->
<script lang="ts">
  import { page } from "$app/state";
  import { followCurrent, tabHref } from "./tabs.ts";

  let {
    tabs,
    current,
    label,
    drops = [],
  }: {
    tabs: readonly { id: string; label: string; count?: number }[];
    /** The id of the open tab. */
    current: string;
    /** What the row is, for a screen reader. */
    label: string;
    /** Parts of the address that belong to one tab and go when another opens. */
    drops?: readonly string[];
  } = $props();

  let row: HTMLElement | undefined = $state();
  $effect(() => {
    if (row) return followCurrent(row);
  });
</script>

<nav class="k-tabs k-page-tabs" aria-label={label} bind:this={row}>
  {#each tabs as t (t.id)}
    <!-- eslint-disable svelte/no-navigation-without-resolve -- the same page with its own query string -->
    <a
      class="k-tab"
      href={tabHref(page.url, t.id, tabs[0]?.id ?? t.id, drops)}
      aria-current={t.id === current ? "page" : undefined}
      data-sveltekit-replacestate
      data-sveltekit-noscroll
      data-sveltekit-keepfocus
    >
      {t.label}{#if t.count !== undefined}<span class="count">{t.count}</span>{/if}
    </a>
    <!-- eslint-enable svelte/no-navigation-without-resolve -->
  {/each}
</nav>
