<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A bar chart over time: one upright bar for each day (or hour) and series from zero, the first and the last time
     under it, and between them what the pointer or the arrow keys read. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Legend from "./Legend.svelte";
  import type { ChartData } from "./rows.ts";
  import { columnPath, place } from "./scale.ts";
  import { atText, pointText } from "./text.ts";

  let { data, title }: { data: ChartData; title: string } = $props();
  let width = $state(0);
  let height = $state(0);
  let read = $state<number | null>(null);

  const count = $derived(data.at.length);
  const at = $derived(read === null || count === 0 ? null : Math.min(read, count - 1));
  const many = $derived(Math.max(1, data.series.length));
  const slot = $derived(width / Math.max(1, count));
  // The bars of one time stand together, with room to the next time and never wider than reads well.
  const group = $derived(Math.max(1, Math.min(slot * 0.8, slot > 12 ? slot - 4 : slot, 44 * many)));
  const thick = $derived(group / many);
  const values = $derived(data.series.flatMap((s) => s.values).map((v) => v ?? 0));
  const min = $derived(values.reduce((a, b) => Math.min(a, b), 0));
  const max = $derived(values.reduce((a, b) => Math.max(a, b), 0));
  const yOf = (v: number) => (min === max ? height : place(v, min, max, height, 4));
  const leftOf = (row: number, i: number) => row * slot + (slot - group) / 2 + i * thick;

  function point(e: PointerEvent & { currentTarget: HTMLElement }) {
    const row = Math.floor((e.clientX - e.currentTarget.getBoundingClientRect().left) / slot);
    read = row >= 0 && row < count ? row : null;
  }
  function keys(e: KeyboardEvent) {
    if (e.key === "Escape") read = null;
    const to = { ArrowLeft: (at ?? 1) - 1, ArrowRight: (at ?? -1) + 1, Home: 0, End: count - 1 }[e.key];
    if (to === undefined || count === 0) return;
    e.preventDefault();
    read = Math.min(count - 1, Math.max(0, to));
  }
</script>

<Legend series={data.series} />
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="db-plot db-plot--columns"
  role="group"
  tabindex="0"
  aria-label={m.barLabel({ title, points: count })}
  bind:clientWidth={width}
  bind:clientHeight={height}
  onpointermove={point}
  onpointerdown={point}
  onpointerleave={() => (read = null)}
  onfocus={(e) => {
    if (e.currentTarget.matches(":focus-visible")) read ??= 0;
  }}
  onblur={() => (read = null)}
  onkeydown={keys}
>
  {#if width > 0}
    <svg {width} {height} aria-hidden="true">
      {#each data.series as s, i (i)}
        <g class={`s${i + 1}`}>
          {#each s.values as v, row (row)}
            {#if v !== null && v !== 0}
              <path class={["bar", row === at && "on"]} d={columnPath(yOf(0), yOf(v), leftOf(row, i), thick)} />
            {/if}
          {/each}
        </g>
      {/each}
      {#if min < 0}<line class="grid zero" x1="0" x2={width} y1={yOf(0)} y2={yOf(0)} />{/if}
    </svg>
  {/if}
  <span class="sr-only" aria-live="polite">{at === null ? "" : pointText(data, at, locale())}</span>
</div>
<div class="db-ends" aria-hidden="true">
  <span>{count > 0 ? atText(data, 0, locale()) : ""}</span>
  <span class="read">{at === null ? "" : pointText(data, at, locale())}</span>
  <span>{count > 1 ? atText(data, count - 1, locale()) : ""}</span>
</div>
