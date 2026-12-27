<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One figure for each UTC day of the period as columns from zero, read by pointer or with the arrow keys; the same
     figures as a table on a press. A day without a known figure has no column. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import "#lib/dashboards/dashboards.css";
  import { nearest, place, valueScale } from "#lib/dashboards/scale.ts";
  import { tickText } from "#lib/dashboards/text.ts";
  import { px } from "#lib/sql/cssom.ts";
  import {
    chartUnit,
    columnPath,
    dayShort,
    dayText,
    measureText,
    measureWord,
    type Day,
    type Measure,
  } from "./model.ts";

  let { days, measure, currency }: { days: readonly Day[]; measure: Measure; currency?: string | null } = $props();
  let width = $state(0);
  let height = $state(0);
  let tip = $state(0);
  let read = $state<number | null>(null);
  let table = $state(false);

  const TOP = 8;
  const BOTTOM = 24;
  const loc = $derived(locale());
  const count = $derived(days.length);
  const at = $derived(read === null || count === 0 ? null : Math.min(read, count - 1));
  const values = $derived(days.flatMap((d) => (d.value === null ? [] : [d.value])));
  const unit = $derived(chartUnit(measure, Math.max(0, ...values), currency));
  const scale = $derived(
    valueScale(
      values.map((v) => v / unit.per),
      Math.max(2, Math.floor((height - TOP - BOTTOM) / 44)),
      true,
    ),
  );
  const labels = $derived(
    scale.ticks.map((t) => (unit.unit ? m.tick({ number: tickText(t, loc), unit: unit.unit }) : tickText(t, loc))),
  );
  const left = $derived(Math.max(...labels.map((l) => l.length)) * 7 + 12);
  const right = $derived(width - 10);
  const base = $derived(height - BOTTOM);
  const step = $derived(count > 0 ? Math.max(0, right - left) / count : 0);
  const xOf = (i: number) => left + step * (i + 0.5);
  const yOf = (v: number) => place(v, scale.min, scale.max, base, TOP);
  const thick = $derived(Math.min(40, Math.max(1, step - 2)));
  const each = $derived(Math.max(1, Math.ceil(count / Math.max(1, Math.floor((right - left) / 72)))));
  const title = $derived(m.chartTitle({ measure: measureWord(measure) }));
  const valueText = (d: Day) => (d.value === null ? m.notKnown() : measureText(d.value, measure, loc, currency));
  const now = $derived(at === null ? undefined : days[at]);
  const tipLeft = $derived.by(() => {
    const x = at === null ? 0 : xOf(at);
    return x + 12 + tip <= width ? x + 12 : Math.max(0, Math.min(x - 12 - tip, width - tip));
  });

  function point(e: PointerEvent & { currentTarget: HTMLElement }) {
    const x = e.clientX - e.currentTarget.getBoundingClientRect().left;
    if (count > 0)
      read = nearest(
        days.map((_, i) => xOf(i)),
        x,
      );
  }
  function keys(e: KeyboardEvent) {
    if (count === 0) return;
    const from = at ?? count - 1;
    if (e.key === "ArrowLeft") read = Math.max(0, from - 1);
    else if (e.key === "ArrowRight") read = Math.min(count - 1, from + 1);
    else if (e.key === "Home") read = 0;
    else if (e.key === "End") read = count - 1;
    else if (e.key === "Escape") read = null;
    else return;
    e.preventDefault();
  }
</script>

<section class="us-day" aria-label={title}>
  <div class="us-day-head">
    <h2>{title}</h2>
    <button class="k-btn k-btn--sm" onclick={() => (table = !table)}>{table ? m.showChart() : m.showTable()}</button>
  </div>
  {#if table}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap us-day-table" tabindex="0" role="region" aria-label={title}>
      <table class="k-grid">
        <thead>
          <tr>
            <th>{m.dayColumn()}</th>
            <th class="num">{measureWord(measure)}</th>
          </tr>
        </thead>
        <tbody>
          {#each days as d (d.day)}
            <tr>
              <td>{dayText(d.day, loc)}</td>
              <td class="num">{valueText(d)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <div class="us-day-plot">
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
      <div
        class="db-plot"
        role="group"
        tabindex="0"
        aria-label={m.chartHelp({ measure: measureWord(measure) })}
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
            {#if at !== null}
              <rect class="band" x={xOf(at) - step / 2} y={TOP} width={step} height={base - TOP} />
            {/if}
            {#each days as d, i (d.day)}
              {#if d.value}
                <path class="bar s1" d={columnPath(xOf(i), base, yOf(d.value / unit.per), thick)} />
              {/if}
              {#if i % each === 0}
                <text
                  x={xOf(i)}
                  y={height - 6}
                  text-anchor={xOf(i) < left + 24 ? "start" : xOf(i) > right - 24 ? "end" : "middle"}
                >
                  {dayShort(d.day, loc)}
                </text>
              {/if}
            {/each}
          </svg>
        {/if}
        {#if now}
          <div
            class="db-tip"
            aria-hidden="true"
            bind:offsetWidth={tip}
            {@attach px("left", tipLeft)}
            {@attach px("top", TOP)}
          >
            <div class="at">{dayText(now.day, loc)}</div>
            <div class="row"><strong>{valueText(now)}</strong><span class="name">{measureWord(measure)}</span></div>
          </div>
        {/if}
        <span class="sr-only" aria-live="polite">{now ? `${dayText(now.day, loc)}: ${valueText(now)}` : ""}</span>
      </div>
    </div>
  {/if}
</section>
