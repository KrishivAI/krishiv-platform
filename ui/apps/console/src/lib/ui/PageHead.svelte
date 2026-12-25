<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of every page, first in `.k-page`: the way back (only on a page below a list), the title, one short line
     under it, its actions at the right, and the page's tabs in one row below. Rules and limits go into `help`, the (i)
     beside the title. At most one primary button; the other actions, and always Delete, go into a `MoreMenu`.

       <PageHead title={m.title()} lead={m.lead()} help={m.rules()} back={{ href: list, label: m.list() }}>
         {#snippet actions()}<button class="k-btn k-btn--primary">…</button>{/snippet}
       </PageHead> -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import HelpTip from "./HelpTip.svelte";

  let {
    title,
    back,
    lead,
    help,
    docs,
    badge,
    actions,
    tabs,
    tabsLabel,
  }: {
    title: string;
    /** The list this page belongs to. */
    back?: { href: string; label: string };
    /** One line of at most 90 characters that says what is here, never a rule. */
    lead?: string;
    help?: string | Snippet;
    /** The documentation page "Learn more" opens, in the help. */
    docs?: string;
    /** Beside the title: a state or a kind. */
    badge?: Snippet;
    actions?: Snippet;
    /** Links with class `k-tab` to the page's views; the open one has `aria-current="page"`. */
    tabs?: Snippet;
    /** What the row of tabs is, for a screen reader. */
    tabsLabel?: string;
  } = $props();
</script>

{#if back}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the caller resolves it -->
  <a class="k-up" href={back.href}>
    <svg class="i sm" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M19 12H5M11 6l-6 6 6 6" /></svg>
    {back.label}
  </a>
{/if}
<div class="k-page-head" class:k-page-head--tabs={tabs}>
  <div class="k-page-title">
    <div class="k-title-row">
      <h1>{title}</h1>
      {#if help}<HelpTip topic={title} {help} {docs} />{/if}
      {@render badge?.()}
    </div>
    {#if lead}<p class="sub">{lead}</p>{/if}
  </div>
  {#if actions}<div class="actions">{@render actions()}</div>{/if}
</div>
{#if tabs}<nav class="k-tabs k-page-tabs" aria-label={tabsLabel}>{@render tabs()}</nav>{/if}
