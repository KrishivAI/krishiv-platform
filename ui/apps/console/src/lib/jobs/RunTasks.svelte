<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A run's tasks: their graph, or a list where they have no order, then the timeline, and the chosen task's log and
     attempts. The address says which task and attempt are open. -->
<script lang="ts">
  import { MediaQuery } from "svelte/reactivity";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as t from "#lib/i18n/gen/jobs-run.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Graph from "#lib/ui/flow/Graph.svelte";
  import Timeline from "#lib/ui/flow/Timeline.svelte";
  import { attemptStateView, type Attempt, type Run } from "./model.ts";
  import { jobVersionQuery } from "./rerun.ts";
  import { runTasks, shownTask } from "./run-tasks.ts";
  import { parseRunView, runGraph, runViewSearch, shownAttempt, timelineRows, type RunView } from "./run-view.ts";

  type Props = {
    ws: string;
    run: Run;
    attempts: readonly Attempt[];
    /** The run has ended: a task without an attempt will not run. */
    over: boolean;
    now: number;
    /** A time as the page writes it. */
    time: (iso: string | null | undefined) => string;
    /** How long an attempt took, or has taken. */
    span: (from: string | null | undefined, to: string | null | undefined) => string;
  };
  let { ws, run, attempts, over, now, time, span }: Props = $props();

  const log = () => import("./RunLog.svelte");
  const output = () => import("./RunOutput.svelte");
  const dbtResults = () => import("./DbtResults.svelte");

  const tasks = $derived(runTasks(attempts));
  const view = $derived(parseRunView(page.url.searchParams));
  const task = $derived(shownTask(tasks, view.task));
  const shown = $derived(task && shownAttempt(task, view));
  const failed = (a: Attempt) => attemptStateView(a.state).tone === "err";

  // The order of the tasks is in the version the run started with. Without it the tasks are a list.
  const version = createQuery(() => jobVersionQuery(ws, run.job_id, run.job_version ?? 0, run.job_version != null));
  const defined = $derived(version.data?.definition.tasks ?? []);
  // That version is the last repair's. An attempt of an earlier pass may have run another one: whether it kept its
  // output is then the server's to say.
  const known = $derived(
    shown?.repair_pass === run.repair_pass || (shown?.repair_pass === 0 && run.first_job_version === run.job_version),
  );
  const keeps = $derived(
    shown?.task_kind === "sql" && (!known || defined.some((d) => d.key === task?.key && d.capture_result)),
  );
  const graph = $derived(
    runGraph(defined, tasks, over, (a) => (a.started_at ? span(a.started_at, a.ended_at) : undefined)),
  );
  const rows = $derived(timelineRows(tasks, (key) => address({ task: key })));

  const address = (next: RunView) =>
    resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", {
      ws,
      job: page.params.job ?? run.job_id,
      run: run.id,
    }) + runViewSearch(next);

  const stacked = new MediaQuery("(max-width: 1023px)", false);
  let title: HTMLElement | undefined = $state();
  /** Where the details are below the list, they take the focus, so that the choice is seen. */
  async function choose(key: string) {
    // A task that has not started has nothing to open.
    if (!tasks.some((one) => one.key === key)) return;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- a resolved path with a query string
    await goto(address({ task: key }), { replace: true, reset: false });
    if (stacked.current) title?.focus();
  }
</script>

{#snippet list()}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.attemptsLabel()}>
    <table class="k-grid k-grid--rows">
      <thead>
        <tr>
          <th>{m.colTask()}</th>
          <th>{m.colState()}</th>
          <th>{m.colTook()}</th>
        </tr>
      </thead>
      <tbody>
        {#each tasks as one (one.key)}
          {@const v = attemptStateView(one.latest.state)}
          <tr class:jb-chosen={one.key === task?.key}>
            <td class="lead">
              <button class="jb-open" aria-current={one.key === task?.key} onclick={() => choose(one.key)}>
                {one.key}
              </button>
            </td>
            <td class="state"><span class={badgeClass(v.tone)}>{v.word}</span></td>
            <td data-label={m.colTook()}>{span(one.latest.started_at, one.latest.ended_at)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/snippet}

<div class="jb-run">
  <div class="jb-run-order">
    {#if version.isLoading}
      <Loading lines={3} />
    {:else if graph.edges.length > 0}
      <Graph {...graph} label={t.graphLabel()} nodeHead={t.graphHead()} selected={task?.key} onselect={choose} />
    {:else}
      {@render list()}
    {/if}
    {#if rows.length > 1}
      <section aria-labelledby="jb-timeline-title">
        <h3 id="jb-timeline-title">{t.timelineTitle()}</h3>
        <Timeline {rows} label={t.timelineLabel()} {now} />
      </section>
    {/if}
  </div>

  {#if task}
    <section class="jb-detail" aria-labelledby="jb-detail-title">
      <h3 id="jb-detail-title" tabindex="-1" bind:this={title}>{m.taskTitle({ task: task.key })}</h3>
      <ol>
        {#each task.attempts as a (`${a.repair_pass}-${a.attempt}`)}
          {@const v = attemptStateView(a.state)}
          <li class:jb-detail-err={a === task.latest && failed(a)}>
            <p>
              <strong>{m.attemptTitle({ n: a.attempt })}</strong>
              <span class={badgeClass(v.tone)}>{v.word}</span>
              {#if a.repair_pass > 0}<span class="jb-quiet">{m.runRepairPass({ n: a.repair_pass })}</span>{/if}
            </p>
            {#if a.error_class}
              <p><code class="qy-error">{a.error_class}</code></p>
            {:else if failed(a)}
              <p class="jb-quiet">{m.failureNoClass()}</p>
            {/if}
            {#if a.replayed}<p class="jb-quiet">{m.attemptReplayed()}</p>{/if}
            {#if a.started_at}
              <p class="jb-quiet">
                <span>{m.runStarted({ time: time(a.started_at) })}</span>
                <span>{m.runTookLine({ took: span(a.started_at, a.ended_at) })}</span>
              </p>
            {/if}
            {#if a.query_ids.length > 0}
              <p>
                {#each a.query_ids as q, i (q)}
                  <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q })}>{m.queryLink({ n: i + 1 })}</a>
                {/each}
              </p>
            {/if}
            {#if a === shown && a.started_at && task.attempts.length > 1}
              <p class="jb-quiet">{t.logShown()}</p>
            {:else if a.started_at && a !== shown}
              <p>
                <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
                <a
                  href={address({ task: task.key, attempt: { pass: a.repair_pass, attempt: a.attempt } })}
                  data-sveltekit-replacestate
                  data-sveltekit-noscroll
                  aria-label={a.repair_pass > 0
                    ? t.logOpenLabelPass({ n: a.attempt, pass: a.repair_pass })
                    : t.logOpenLabel({ n: a.attempt })}
                >
                  {t.logOpen()}
                </a>
                <!-- eslint-enable svelte/no-navigation-without-resolve -->
              </p>
            {/if}
          </li>
        {/each}
      </ol>
    </section>
    <div class="jb-run-log">
      {#if shown?.started_at}
        {@const of = { ws, run: run.id, task: task.key, pass: shown.repair_pass, attempt: shown.attempt }}
        <Lazy load={log} loading={Loading}>
          {#snippet children(RunLog)}
            {#key `${of.task} ${of.pass}.${of.attempt}`}
              <RunLog {of} />
            {/key}
          {/snippet}
        </Lazy>
        {#if shown.ended_at && keeps}
          <Lazy load={output} loading={Loading}>
            {#snippet children(RunOutput)}
              {#key `${of.task} ${of.pass}.${of.attempt}`}
                <RunOutput {of} />
              {/key}
            {/snippet}
          </Lazy>
        {/if}
        {#if shown.ended_at && shown.task_kind === "dbt"}
          <Lazy load={dbtResults} loading={Loading}>
            {#snippet children(DbtResults)}
              {#key `${of.task} ${of.pass}.${of.attempt}`}
                <DbtResults {of} />
              {/key}
            {/snippet}
          </Lazy>
        {/if}
      {:else}
        <p class="jb-quiet">{t.logNotStarted()}</p>
      {/if}
    </div>
  {/if}
</div>
