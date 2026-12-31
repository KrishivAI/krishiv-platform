<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A bar chart in SVG: one band for each row with its name on the left, a bar for each series from zero, and the
     value at the bar's end, so it needs no value axis. A band is the target for the pointer and the arrow keys. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Legend from "./Legend.svelte";
  import { MAX_BARS, type ChartData } from "./rows.ts";
  import { barPath, place } from "./scale.ts";
  import { cut, pointText, valueText } from "./text.ts";
  import Tooltip from "./Tooltip.svelte";

  let {
    data,
    title,
    lined = false,
  }: {
    data: ChartData;
    title: string;
    /** As rows with a line between them, each value at the row's end. */
    lined?: boolean;
  } = $props();
  let width = $state(0);
  let height = $state(0);
  let read = $state<number | null>(null);
  let box = $state<HTMLElement>();

  const names = $derived(data.names.slice(0, MAX_BARS));
  const count = $derived(names.length);
  const at = $derived(read === null || count === 0 ? null : Math.min(read, count - 1));
  const many = $derived(data.series.length);
  const thick = $derived(many === 1 ? (lined ? 16 : 18) : many === 2 ? 14 : 10);
  const group = $derived(many * (thick + 2) - 2);
  // Bands share the panel's height when the bars are few; many bars keep their least band and the panel scrolls.
  const band = $derived(
    lined
      ? Math.max(44, group + 16)
      : Math.max(28, group + 10, Math.min(group + 30, Math.floor(height / Math.max(1, count)))),
  );
  // Values stand beside bars of at least 14 px; thinner ones have them in the tooltip and the table.
  const told = $derived(many <= 2);
  const ends = $derived(data.series.map((s) => s.values.slice(0, MAX_BARS)));
  const texts = $derived(ends.map((vs) => vs.map((v) => (v === null ? "" : valueText(v, locale())))));
  const min = $derived(Math.min(0, ...ends.flat().map((v) => v ?? 0)));
  const max = $derived(Math.max(0, ...ends.flat().map((v) => v ?? 0)));
  /** The values stand under each other at the right. */
  const aside = $derived(lined && many === 1 && min >= 0);
  const tip = $derived(told ? Math.max(0, ...texts.flat().map((t) => t.length)) * (lined ? 8 : 7.5) + 10 : 4);
  const label = $derived(Math.min(width * 0.38, 200, Math.max(0, ...names.map((n) => Array.from(n).length)) * 7 + 12));
  const from = $derived(label + (min < 0 ? tip : 0));
  const to = $derived(Math.max(from + 8, width - (max > 0 ? tip : 4)));
  const xOf = (v: number) => (min === max ? from : place(v, min, max, from, to));

  function point(e: PointerEvent & { currentTarget: HTMLElement }) {
    const row = Math.floor(
      (e.clientY - e.currentTarget.getBoundingClientRect().top + e.currentTarget.scrollTop) / band,
    );
    read = row >= 0 && row < count ? row : null;
  }
  function keys(e: KeyboardEvent) {
    if (count === 0) return;
    const to =
      e.key === "ArrowUp"
        ? (at ?? 1) - 1
        : e.key === "ArrowDown"
          ? (at ?? -1) + 1
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? count - 1
              : null;
    if (e.key === "Escape") read = null;
    if (to === null) return;
    e.preventDefault();
    read = Math.min(count - 1, Math.max(0, to));
    if (!box) return;
    const top = read * band;
    if (top < box.scrollTop) box.scrollTop = top;
    else if (top + band > box.scrollTop + height) box.scrollTop = top + band - height;
  }
</script>

<Legend series={data.series} />
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="db-plot db-plot--bars"
  role="group"
  tabindex="0"
  aria-label={m.barLabel({ title, points: count })}
  bind:this={box}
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
    <svg {width} height={count * band} aria-hidden="true">
      {#if at !== null}<rect class="band" x="0" y={at * band} {width} height={band} rx="4" />{/if}
      {#each names as n, r (r)}
        <text x="0" y={r * band + band / 2 + 4}>{cut(n, label - 12)}</text>
      {/each}
      {#if lined}
        {#each { length: count }, r (r)}<line
            class="grid"
            x1="0"
            x2={width}
            y1={(r + 1) * band - 0.5}
            y2={(r + 1) * band - 0.5}
          />{/each}
      {/if}
      <line class="grid zero" x1={xOf(0)} x2={xOf(0)} y1="0" y2={count * band} />
      {#each ends as values, i (i)}
        <g class={`s${i + 1}`}>
          {#each values as v, r (r)}
            {#if v !== null}
              {@const y = r * band + (band - group) / 2 + i * (thick + 2)}
              <path class="bar" d={barPath(xOf(0), xOf(v), y, thick)} />
              {#if told}
                <text
                  class="value"
                  x={aside ? width : xOf(v) + (v < 0 ? -6 : 6)}
                  y={y + thick / 2 + 4}
                  text-anchor={aside || v < 0 ? "end" : "start"}
                >
                  {texts[i]?.[r]}
                </text>
              {/if}
            {/if}
          {/each}
        </g>
      {/each}
    </svg>
    {#if at !== null}<Tooltip {data} {at} x={Math.min(xOf(0) + 40, width / 2)} y={(at + 1) * band} {width} />{/if}
  {/if}
  <span class="sr-only" aria-live="polite">{at === null ? "" : pointText(data, at, locale())}</span>
</div>
