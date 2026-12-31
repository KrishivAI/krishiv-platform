<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A line chart in SVG, sized by its panel: one value axis, round ticks, a gap where a value is missing, and one
     crosshair that reads every series, by pointer or with the arrow keys. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Legend from "./Legend.svelte";
  import type { ChartData } from "./rows.ts";
  import { linePath, nearest, place, timeTicks, valueScale } from "./scale.ts";
  import { cut, pointText, tickText, timeTick } from "./text.ts";
  import Tooltip from "./Tooltip.svelte";

  let { data, title }: { data: ChartData; title: string } = $props();
  let width = $state(0);
  let height = $state(0);
  let read = $state<number | null>(null);

  const TOP = 8;
  const BOTTOM = 24;
  const count = $derived(data.at.length);
  const at = $derived(read === null || count === 0 ? null : Math.min(read, count - 1));
  const scale = $derived(
    valueScale(
      data.series.flatMap((s) => s.values.filter((v) => v !== null)),
      Math.max(2, Math.floor((height - TOP - BOTTOM) / 44)),
    ),
  );
  const labels = $derived(scale.ticks.map((t) => tickText(t, locale())));
  const left = $derived(Math.max(...labels.map((l) => l.length)) * 7 + 12);
  const right = $derived(width - 10);
  const base = $derived(height - BOTTOM);
  const first = $derived(data.at[0] ?? 0);
  const last = $derived(data.at.at(-1) ?? 0);
  const xOf = (v: number) => place(v, first, last, left, right);
  const yOf = (v: number) => place(v, scale.min, scale.max, base, TOP);
  const places = $derived(data.at.map(xOf));
  const room = $derived(Math.max(1, Math.floor((right - left) / 84)));
  const ticks = $derived.by((): { x: number; text: string }[] => {
    if (count === 0) return [];
    if (data.axis === "time") {
      // No finer than the points: a value per day has days on its axis, however wide it is.
      const times = timeTicks(first, last, Math.min(room, Math.max(2, count)));
      return times.map((t) => ({ x: xOf(t), text: timeTick(t, times, locale()) }));
    }
    if (data.axis === "number") {
      return valueScale([first, last], room)
        .ticks.filter((t) => t >= first && t <= last)
        .map((t) => ({ x: xOf(t), text: tickText(t, locale()) }));
    }
    const each = Math.ceil(count / room);
    return places.flatMap((x, i) => (i % each === 0 ? [{ x, text: cut(data.names[i] ?? "", 76) }] : []));
  });
  // A value with none on either side draws no line, so it gets a dot.
  const alone = (values: (number | null)[], i: number) =>
    values[i] !== null && (values[i - 1] ?? null) === null && (values[i + 1] ?? null) === null;

  function point(e: PointerEvent & { currentTarget: HTMLElement }) {
    if (count > 0) read = nearest(places, e.clientX - e.currentTarget.getBoundingClientRect().left);
  }
  function keys(e: KeyboardEvent) {
    if (count === 0) return;
    const now = at ?? count - 1;
    const to =
      e.key === "ArrowLeft"
        ? now - 1
        : e.key === "ArrowRight"
          ? now + 1
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? count - 1
              : null;
    if (e.key === "Escape") read = null;
    if (to === null) return;
    e.preventDefault();
    read = Math.min(count - 1, Math.max(0, to));
  }
</script>

<Legend series={data.series} />
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
  class="db-plot"
  role="group"
  tabindex="0"
  aria-label={m.lineLabel({ title, points: count })}
  bind:clientWidth={width}
  bind:clientHeight={height}
  onpointermove={point}
  onpointerdown={point}
  onpointerleave={() => (read = null)}
  onfocus={(e) => {
    if (e.currentTarget.matches(":focus-visible")) read ??= count - 1;
  }}
  onblur={() => (read = null)}
  onkeydown={keys}
>
  {#if width > 0 && height > 0}
    <svg {width} {height} aria-hidden="true">
      {#each scale.ticks as t, i (t)}
        <line class={["grid", t === 0 && "zero"]} x1={left} x2={right} y1={yOf(t)} y2={yOf(t)} />
        <text x={left - 8} y={yOf(t) + 4} text-anchor="end">{labels[i]}</text>
      {/each}
      {#each ticks as t, i (i)}
        <text x={t.x} y={height - 6} text-anchor={t.x < left + 24 ? "start" : t.x > right - 24 ? "end" : "middle"}>
          {t.text}
        </text>
      {/each}
      {#if at !== null}<line class="cross" x1={places[at]} x2={places[at]} y1={TOP} y2={base} />{/if}
      {#each data.series as s, i (i)}
        <g class={`s${i + 1}`}>
          <path
            class="line"
            d={linePath(s.values.map((v, j) => ({ x: places[j] ?? 0, y: v === null ? null : yOf(v) })))}
          />
          {#each s.values as v, j (j)}
            {#if v !== null && (j === at || alone(s.values, j))}<circle
                class="dot"
                cx={places[j]}
                cy={yOf(v)}
                r="5"
              />{/if}
          {/each}
        </g>
      {/each}
    </svg>
    {#if at !== null}<Tooltip {data} {at} x={places[at] ?? 0} y={TOP} {width} />{/if}
  {/if}
  <span class="sr-only" aria-live="polite">{at === null ? "" : pointText(data, at, locale())}</span>
</div>
