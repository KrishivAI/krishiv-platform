<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The way back on a page two or more steps below a list: a link per step, then this page. In a narrow window the row
     scrolls sideways and starts at its end, where the nearest step is. A page one step below a list has `PageHead`'s
     `back` instead, never both. Pages pass the steps to `PageHead` as `crumbs`. -->
<script lang="ts">
  import * as f from "#lib/i18n/gen/frame.ts";
  import { followCurrent } from "./tabs.ts";

  let { steps, current }: { steps: readonly { href: string; label: string }[]; current: string } = $props();

  let row: HTMLElement | undefined = $state();
  // Names and the font can arrive after the row, so it is kept at its end, not put there once.
  $effect(() => (row ? followCurrent(row) : undefined));
</script>

<nav class="k-crumbs" aria-label={f.crumbs()} bind:this={row}>
  {#each steps as step (step.href)}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the caller resolves it -->
    <span><a href={step.href}>{step.label}</a></span>
  {/each}
  <span aria-current="page">{current}</span>
</nav>
