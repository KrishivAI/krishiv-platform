<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Runs tab of a job: its runs, newest first. The page reads them, for its own head; this shows them. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { runStateView, runTook, triggerKindText, type Run } from "#lib/jobs/model.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { GRID_RUNS } from "#lib/jobs/run-view.ts";
  import Empty from "#lib/states/Empty.svelte";
  import JobGrid from "./JobGrid.svelte";

  let {
    ws,
    job,
    runs,
    tasks,
    now,
    more,
  }: {
    ws: string;
    /** The job's id. */
    job: string;
    runs: Run[];
    /** The keys of the job's tasks now, in its order. */
    tasks: readonly string[];
    now: number;
    /** Reads the next page, while there is one. */
    more: { busy: boolean; read: () => void } | undefined;
  } = $props();

  const loc = $derived(locale());
  const took = (r: Run) => {
    const ms = runTook(r, now);
    return ms === undefined ? m.noValue() : durationText(ms, loc);
  };
</script>

{#if runs.length === 0}
  <Empty title={m.noRunsTitle()} body={m.noRunsBody()} icon="jobs" />
{:else}
  <!-- With one task, the list below says the same. -->
  {#if tasks.length > 1}<JobGrid {ws} {job} {tasks} runs={runs.slice(0, GRID_RUNS)} {now} />{/if}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.runsLabel()}>
    <table class="k-grid k-grid--cards">
      <thead>
        <tr>
          <th>{m.colRun()}</th>
          <th>{m.colState()}</th>
          <th>{m.colTrigger()}</th>
          <th>{m.colQueued()}</th>
          <th>{m.colTook()}</th>
        </tr>
      </thead>
      <tbody>
        {#each runs as r (r.id)}
          {@const v = runStateView(r.state)}
          <tr>
            <td class="lead" data-label={m.colRun()}>
              <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job, run: r.id })}>{r.id}</a>
            </td>
            <td data-label={m.colState()}><span class={badgeClass(v.tone)}>{v.word}</span></td>
            <td data-label={m.colTrigger()}>{triggerKindText(r.trigger_kind)}</td>
            <td data-label={m.colQueued()}>{r.queued_at ? startedText(r.queued_at, now, loc) : m.noValue()}</td>
            <td data-label={m.colTook()}>{took(r)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if more}
      <div class="k-grid-foot">
        <button class="k-btn k-btn--sm" disabled={more.busy} onclick={more.read}>{m.showMore()}</button>
      </div>
    {/if}
  </div>
{/if}
