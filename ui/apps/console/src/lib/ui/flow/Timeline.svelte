<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When each task of a run ran: a row per task and a bar per attempt, on one axis from the first start. -->
<script lang="ts">
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/flow.ts";
  import { markOf, share } from "./state.ts";
  import StateMark from "./StateMark.svelte";
  import { elapsed, spanOf, ticks, type Bar, type TimelineRow } from "./timeline.ts";

  type Props = {
    rows: readonly TimelineRow[];
    label: string;
    /** The time in milliseconds, for what still runs; the page moves it on. */
    now: number;
  };
  let { rows, label, now }: Props = $props();

  const span = $derived(
    spanOf(
      rows.flatMap((r) => r.bars),
      now,
    ) ?? { from: now, to: now },
  );
  const length = $derived(Math.max(1, span.to - span.from));
  const marks = $derived(ticks(length));

  const took = (bars: readonly Bar[]) => {
    const s = spanOf(bars, now);
    return s ? durationText(s.to - s.from) : "–";
  };
  const attempt = (bar: Bar) =>
    m.attempt({ title: bar.title, state: bar.state.word, took: took([bar]), at: elapsedAt(bar.from) });
  const elapsedAt = (time: number) => durationText(time - span.from);
</script>

<div class="fl-time">
  <div class="fl-line fl-line--axis" aria-hidden="true">
    <span class="fl-axis">{m.sinceStart()}</span>
    <span class="fl-track">
      <span class="fl-inner">
        {#each marks as at (at)}<span class="fl-tick" {@attach share("left", at / length)}>{elapsed(at)}</span>{/each}
      </span>
    </span>
    <span class="fl-took">{m.took()}</span>
  </div>
  <ol aria-label={label}>
    {#each rows as row (row.id)}
      <li class="fl-line">
        <span class="fl-who">
          <StateMark state={row.state} />
          <span class="fl-text">
            {#if row.href}
              <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page that uses this resolved it -->
              <a href={row.href}>{row.title}</a>{:else}<span class="fl-title">{row.title}</span>{/if}
            <span class="fl-under">{[row.state.word, row.note].filter(Boolean).join(", ")}</span>
          </span>
        </span>
        <span class="fl-track">
          <span class="fl-inner">
            {#each marks as at (at)}<span class="fl-rule" {@attach share("left", at / length)}></span>{/each}
            {#each row.bars as bar, i (i)}
              {@const from = (bar.from - span.from) / length}
              <span
                class={["fl-bar", `fl-bar--${markOf(bar.state)}`, bar.to === undefined && "fl-bar--open"]}
                title={attempt(bar)}
                {@attach share("left", from)}
                {@attach share("width", (Math.max(bar.from, bar.to ?? now) - span.from) / length - from)}
              >
                <span class="sr-only">{attempt(bar)}</span>
              </span>
            {/each}
          </span>
        </span>
        <span class="fl-took"><span class="sr-only">{m.took()} </span>{took(row.bars)}</span>
      </li>
    {/each}
  </ol>
</div>

<style>
  .fl-time ol {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .fl-line {
    display: grid;
    grid-template-columns: 200px minmax(0, 1fr) 88px;
    column-gap: var(--space-3);
    align-items: stretch;
    min-height: 48px;
    border-bottom: 1px solid var(--border);
  }
  ol .fl-line:last-child {
    border-bottom: 0;
  }
  .fl-line--axis {
    min-height: 28px;
    align-items: center;
    color: var(--muted);
    font-size: 13px;
  }
  .fl-who {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .fl-text {
    display: grid;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .fl-text a,
  .fl-title {
    font-weight: 600;
  }
  .fl-text a {
    min-width: 0;
    min-height: 24px;
  }
  .fl-under {
    color: var(--text-2);
    font-size: 13px;
  }
  /* The room at the end is for the least width of a bar that starts there. */
  .fl-track {
    display: block;
    padding-right: 4px;
  }
  .fl-inner {
    position: relative;
    display: block;
    height: 100%;
    min-height: 20px;
  }
  .fl-tick {
    position: absolute;
    top: 0;
    padding-left: 4px;
    line-height: 20px;
    white-space: nowrap;
  }
  .fl-rule {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 1px;
    background: var(--border);
  }
  .fl-bar {
    position: absolute;
    top: calc(50% - 7px);
    box-sizing: border-box;
    min-width: 4px;
    height: 14px;
    border: 1px solid var(--surface);
    border-radius: 4px;
    background-color: var(--muted);
  }
  .fl-bar--ok {
    background-color: var(--ok);
  }
  .fl-bar--warn {
    background-color: var(--warn);
  }
  .fl-bar--run {
    background-color: var(--info);
  }
  /* Striped too, so that a failed attempt stands out without its colour. */
  .fl-bar--err {
    background-color: var(--err);
    background-image: repeating-linear-gradient(135deg, transparent 0 4px, var(--surface) 4px 6px);
  }
  /* Still running: no end yet. */
  .fl-bar--open {
    border-right: 3px dotted var(--surface);
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }
  .fl-took {
    align-self: center;
    text-align: right;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  @media (max-width: 767px) {
    .fl-line {
      grid-template-columns: minmax(0, 1fr) auto;
      padding: 8px 0;
    }
    .fl-track {
      grid-row: 2;
      grid-column: 1 / -1;
    }
    .fl-line--axis .fl-took {
      display: none;
    }
    .fl-line--axis {
      padding-bottom: 0;
    }
  }
</style>
