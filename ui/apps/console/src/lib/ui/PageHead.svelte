<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of every page, first in `.k-page`: the way back (`back` one step below a list,
     `crumbs` two or more steps below, never both), the title, one short line
     under it, its actions at the right, and the page's tabs in one row below. Rules and limits go into `help`, the (i)
     beside the title. At most one primary button; the other actions, and always Delete, go into a `MoreMenu`.

       <PageHead title={m.title()} lead={m.lead()} help={m.rules()} back={{ href: list, label: m.list() }}>
         {#snippet actions()}<button class="k-btn k-btn--primary">…</button>{/snippet}
       </PageHead> -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import Crumbs from "./Crumbs.svelte";
  import HelpTip from "./HelpTip.svelte";
  import { followCurrent } from "./tabs.ts";

  let {
    title,
    back,
    crumbs,
    lead,
    help,
    docs,
    badge,
    actions,
    bar = false,
    tabs,
    tabsLabel,
  }: {
    title: string;
    /** The list this page belongs to. */
    back?: { href: string; label: string; onclick?: (e: MouseEvent) => void };
    /** The steps above this page, the outermost first; the title is the last one. */
    crumbs?: readonly { href: string; label: string }[];
    /** One line of at most 90 characters that says what is here, never a rule; a snippet where it holds a control. */
    lead?: string | Snippet;
    help?: string | Snippet;
    /** The documentation page "Learn more" opens, in the help. */
    docs?: string;
    /** Beside the title: a state or a kind. */
    badge?: Snippet;
    actions?: Snippet;
    /** On a phone the actions stay in reach, in a bar above the menu. For the page's one or two main buttons. */
    bar?: boolean;
    /** Links with class `k-tab` to the page's views; the open one has `aria-current="page"`. */
    tabs?: Snippet;
    /** What the row of tabs is, for a screen reader. */
    tabsLabel?: string;
  } = $props();

  let row: HTMLElement | undefined = $state();
  $effect(() => {
    if (row) return followCurrent(row);
  });
</script>

{#if crumbs}
  <Crumbs steps={crumbs} current={title} />
{:else if back}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the caller resolves it -->
  <a class="k-up" href={back.href} onclick={back.onclick}>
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
    {#if typeof lead === "string"}<p class="sub">{lead}</p>{:else if lead}<div class="sub">{@render lead()}</div>{/if}
  </div>
  {#if actions}<div class={["actions", bar && "actions--bar"]}>{@render actions()}</div>{/if}
</div>
{#if tabs}<nav class="k-tabs k-page-tabs" aria-label={tabsLabel} bind:this={row}>{@render tabs()}</nav>{/if}
