<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The last runs of a job, newest first, as a row of marks. -->
<script lang="ts" module>
  import type { State } from "./state.ts";

  /** `title` names the run, such as "25 Dec, 02:00". */
  export type StripRun = { id: string; title: string; state: State; href?: string };
  const SHOWN = 10;
</script>

<script lang="ts">
  import * as m from "#lib/i18n/gen/flow.ts";
  import StateMark from "./StateMark.svelte";

  /** `runs` newest first; `label` such as "Last runs of daily_orders". */
  let { runs, label }: { runs: readonly StripRun[]; label: string } = $props();
</script>

{#if runs.length === 0}
  <span class="fl-none">{m.noRuns()}</span>
{:else}
  <ol class="fl-runs" aria-label={label}>
    {#each runs.slice(0, SHOWN) as run (run.id)}
      {@const text = m.ofRun({ run: run.title, state: run.state.word })}
      <li title={text}>
        {#if run.href}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page that uses this resolved it -->
          <a href={run.href} aria-label={text}><StateMark state={run.state} /></a>
        {:else}
          <StateMark state={run.state} label={text} />
        {/if}
      </li>
    {/each}
  </ol>
{/if}

<style>
  .fl-none {
    color: var(--muted);
  }
  .fl-runs {
    display: flex;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .fl-runs li,
  .fl-runs a {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    min-width: 0;
    height: 24px;
    min-height: 0;
    border-radius: var(--radius-xs);
  }
  .fl-runs a:hover {
    background: var(--row-hover);
  }
  @media (max-width: 767px), (pointer: coarse) {
    .fl-runs {
      max-width: 400px;
    }
    .fl-runs li {
      flex: 1 1 0;
      max-width: 40px;
      height: 44px;
    }
    .fl-runs a {
      width: 100%;
      height: 100%;
    }
  }
</style>
