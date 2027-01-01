<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A SQL cell's rows as the SQL page's chart, loaded with the first cell that shows one. -->
<script lang="ts">
  import "#lib/sql/sql.css";
  import type { ComponentProps } from "svelte";
  import type { Picked } from "#lib/sql/chart.ts";
  import ResultChart from "#lib/sql/ResultChart.svelte";

  let {
    rows,
    picked,
    onpick,
  }: { rows: ComponentProps<typeof ResultChart>["rows"]; picked: Picked; onpick: (p: Picked) => void } = $props();
</script>

<ResultChart {rows} chartFirst bind:picked={() => picked, onpick} />
