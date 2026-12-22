<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The key of a chart with two or more series; one series is named by the panel's title. -->
<script lang="ts">
  import type { Series } from "./rows.ts";

  let { series }: { series: Series[] } = $props();
</script>

{#if series.length > 1}
  <ul class="db-legend">
    {#each series as s, i (i)}<li>
        <span class={["key", `s${i + 1}`]}></span><span class="name">{s.name}</span>
      </li>{/each}
  </ul>
{/if}
