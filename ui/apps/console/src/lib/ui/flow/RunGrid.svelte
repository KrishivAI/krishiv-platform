<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How each task ended in each run: a row per task, a column per run, newest first. The arrow keys move in it. A phone
     has the eight newest runs, under each task's name. -->
<script lang="ts" module>
  import type { State } from "./state.ts";

  export type GridRun = { id: string; title: string; state: State; href?: string };
  export type GridTask = { id: string; title: string };
  export type GridCell = { state: State; href?: string };
</script>

<script lang="ts">
  import { MediaQuery } from "svelte/reactivity";
  import * as m from "#lib/i18n/gen/flow.ts";
  import StateMark from "./StateMark.svelte";

  type Props = {
    /** Newest first. */
    runs: readonly GridRun[];
    tasks: readonly GridTask[];
    /** Undefined when the task was not in that run. */
    cell: (run: GridRun, task: GridTask) => GridCell | undefined;
    label: string;
    /** The name of the first column, such as "Task". */
    taskHead: string;
  };
  let { runs, tasks, cell, label, taskHead }: Props = $props();

  let grid: HTMLElement;
  // The one cell in the tab order: its row (0 is the runs' own row) and its column.
  let at = $state({ row: 1, column: 0 });
  // A phone does not show the runs' row or the runs after the eighth (styles below), so the one cell is never there.
  const phone = new MediaQuery("(max-width: 767px)", false);
  const here = $derived({
    row: Math.max(phone.current ? 1 : 0, Math.min(at.row, tasks.length)),
    column: Math.max(0, Math.min(at.column, (phone.current ? Math.min(runs.length, 8) : runs.length) - 1)),
  });
  const stop = (row: number, column: number) => (here.row === row && here.column === column ? 0 : -1);

  function move(row: number, column: number): void {
    const next = grid.querySelector<HTMLElement>(`[data-at="${row}:${column}"]`);
    // A phone does not show the runs' row or the older runs.
    if (!next?.checkVisibility()) return;
    at = { row, column };
    next.focus();
  }

  function onkeydown(e: KeyboardEvent): void {
    if (e.altKey || e.metaKey || e.shiftKey) return;
    const { row, column } = here;
    const shown = [...grid.querySelectorAll<HTMLElement>(`[data-at^="${row}:"]`)].filter((c) => c.checkVisibility());
    const to: Record<string, [number, number]> = {
      ArrowLeft: [row, column - 1],
      ArrowRight: [row, column + 1],
      ArrowUp: [row - 1, column],
      ArrowDown: [row + 1, column],
      Home: [e.ctrlKey ? 1 : row, 0],
      End: [e.ctrlKey ? tasks.length : row, shown.length - 1],
    };
    if (!Object.hasOwn(to, e.key) || (e.ctrlKey && e.key.startsWith("Arrow"))) return;
    e.preventDefault();
    move(...to[e.key]);
  }

  function onfocusin(e: FocusEvent): void {
    const place = (e.target as HTMLElement).dataset.at?.split(":").map(Number);
    if (place) at = { row: place[0], column: place[1] };
  }
</script>

{#snippet mark(row: number, column: number, text: string, state: State | undefined, href: string | undefined)}
  {#if href}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page that uses this resolved it -->
    <a {href} title={text} aria-label={text} data-at="{row}:{column}" tabindex={stop(row, column)}>
      {#if state}<StateMark {state} />{/if}
    </a>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <span role="img" title={text} aria-label={text} data-at="{row}:{column}" tabindex={stop(row, column)}>
      {#if state}<StateMark {state} />{:else}<span class="fl-gone" aria-hidden="true">·</span>{/if}
    </span>
  {/if}
{/snippet}

<p class="fl-order">{m.newestFirst()}</p>
<div class="fl-over">
  <div bind:this={grid} class="fl-grid" role="grid" tabindex="-1" aria-label={label} {onkeydown} {onfocusin}>
    <div class="fl-row fl-row--runs" role="row">
      <span class="fl-task" role="columnheader">{taskHead}</span>
      {#each runs as run, c (run.id)}
        <span class="fl-cell" role="columnheader">
          <span class="fl-run">{run.title}</span>
          {@render mark(0, c, m.ofRun({ run: run.title, state: run.state.word }), run.state, run.href)}
        </span>
      {/each}
    </div>
    {#each tasks as task, r (task.id)}
      <div class="fl-row" role="row">
        <span class="fl-task" role="rowheader">{task.title}</span>
        {#each runs as run, c (run.id)}
          {@const found = cell(run, task)}
          {@const names = { task: task.title, run: run.title }}
          <span class="fl-cell" role="gridcell">
            {@render mark(
              r + 1,
              c,
              found ? m.ofTask({ ...names, state: found.state.word }) : m.notInRun(names),
              found?.state,
              found?.href,
            )}
          </span>
        {/each}
      </div>
    {/each}
  </div>
</div>

<style>
  .fl-order {
    margin: 0 0 var(--space-2);
    color: var(--muted);
    font-size: 13px;
  }
  .fl-over {
    overflow-x: auto;
  }
  .fl-grid {
    width: max-content;
    min-width: 100%;
  }
  .fl-row {
    display: flex;
    align-items: stretch;
    border-bottom: 1px solid var(--border);
  }
  .fl-row:last-child {
    border-bottom: 0;
  }
  .fl-task {
    position: sticky;
    left: 0;
    z-index: 1;
    box-sizing: border-box;
    flex: none;
    display: flex;
    align-items: center;
    width: 200px;
    padding: 4px var(--space-3) 4px 0;
    background: var(--bg);
    font-weight: 600;
    overflow-wrap: anywhere;
  }
  .fl-cell {
    flex: none;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: flex-end;
    width: 64px;
    min-width: 0;
  }
  .fl-run {
    padding-top: 4px;
    color: var(--text-2);
    font-size: 12px;
    line-height: 16px;
    text-align: center;
  }
  .fl-row--runs .fl-task {
    align-items: flex-end;
    padding-bottom: 8px;
    color: var(--muted);
    font-size: 13px;
  }
  .fl-cell [data-at] {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    min-width: 0;
    height: var(--row-h);
    min-height: 0;
    border-radius: var(--radius-xs);
  }
  .fl-cell a:hover {
    background: var(--row-hover);
  }
  .fl-cell [data-at]:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .fl-gone {
    color: var(--muted);
  }
  @media (max-width: 767px) {
    .fl-grid {
      width: 100%;
    }
    .fl-row {
      flex-wrap: wrap;
    }
    .fl-row--runs {
      display: none;
    }
    .fl-task {
      position: static;
      width: 100%;
      padding: 8px 0 0;
    }
    .fl-cell {
      flex: 1 0 40px;
      max-width: 44px;
    }
    .fl-cell [data-at] {
      height: 44px;
    }
    /* After the name and eight runs. */
    .fl-cell:nth-child(n + 10) {
      display: none;
    }
  }
</style>
