<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Empty: one line that says what will be here and the one action that fills it; never a bare "No data". Without a
     `body` it is one row. The action is left out where the page's title row already has it. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import type { IconName } from "#lib/ui/icons.ts";

  let {
    title,
    body,
    heading = 3,
    actions,
  }: {
    title: string;
    body?: string;
    /** Not drawn: an empty page has words and a button only. Pages stop passing it as they are rebuilt. */
    icon?: IconName;
    /** 1 when this is all the page shows, so that the page has its heading; 2 straight under the page's title. */
    heading?: 1 | 2 | 3;
    actions?: Snippet;
  } = $props();
</script>

<div class="k-empty" class:k-empty--line={!body}>
  <svelte:element this={`h${heading}`}>{title}</svelte:element>
  {#if body}<p>{body}</p>{/if}
  {#if actions}<div class="acts">{@render actions()}</div>{/if}
</div>
