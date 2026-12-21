<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A chart's tooltip: the place read, then each series with its value first. It follows the pointer or the key
     focus and never takes the pointer; a screen reader gets the same text from the chart's live region. -->
<script lang="ts">
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { px } from "#lib/sql/cssom.ts";
  import type { ChartData } from "./rows.ts";
  import { atText, fullText } from "./text.ts";

  let { data, at, x, y, width }: { data: ChartData; at: number; x: number; y: number; width: number } = $props();
  let own = $state(0);
  // Beside the mark, on the side with room; on a narrow chart inside its edges.
  const left = $derived(x + 12 + own <= width ? x + 12 : Math.max(0, Math.min(x - 12 - own, width - own)));
</script>

<div class="db-tip" aria-hidden="true" bind:offsetWidth={own} {@attach px("left", left)} {@attach px("top", y)}>
  <div class="at">{atText(data, at, locale())}</div>
  {#each data.series as s, i (i)}
    <div class="row">
      {#if data.series.length > 1}<span class={["key", `s${i + 1}`]}></span>{/if}
      <strong>{fullText(s.values[at] ?? null, locale())}</strong>
      <span class="name">{s.name}</span>
    </div>
  {/each}
</div>
