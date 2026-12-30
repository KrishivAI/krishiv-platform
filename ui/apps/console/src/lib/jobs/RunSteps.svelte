<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A run's steps, in their order, with how each went; the chosen one's attempts and log under them. The picture of
     their order and the timeline open on a press. The address says which step and attempt are open. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { tick } from "svelte";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as t from "#lib/i18n/gen/jobs-run.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Graph from "#lib/ui/flow/Graph.svelte";
  import Timeline from "#lib/ui/flow/Timeline.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { stateIcon } from "./state-icon.ts";
  import { attemptStateView, type Attempt, type Run } from "./model.ts";
  import { jobVersionQuery } from "./rerun.ts";
  import { runTasks } from "./run-tasks.ts";
  import {
    attemptTook,
    parseRunView,
    runGraph,
    runViewSearch,
    shownAttempt,
    timelineRows,
    type RunView,
  } from "./run-view.ts";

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

  const tasks = $derived(runTasks(attempts));
  const view = $derived(parseRunView(page.url.searchParams));
  const task = $derived(tasks.find((one) => one.key === view.task));
  const shown = $derived(task && shownAttempt(task, view));
  const failed = (a: Attempt) => attemptStateView(a.state).tone === "err";

  // The order of the tasks is in the version the run started with. Without it the tasks are a list.
  const version = createQuery(() => jobVersionQuery(ws, run.job_id, run.job_version ?? 0, run.job_version != null));
  const defined = $derived(version.data?.definition.tasks ?? []);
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

  /** "31 seconds", "Failed after 11 seconds", "Did not run". A step kept back by a failed one did not go wrong itself. */
  function wentText(key: string, word: string): string {
    const latest = tasks.find((one) => one.key === key)?.latest;
    if (!latest || latest.state === "upstream_failed") return over ? t.taskDidNotRun() : word;
    const v = attemptStateView(latest.state);
    const took = attemptTook(latest, locale());
    if (took === undefined || v.busy) return v.word;
    return v.tone === "ok" ? took : m.endedAfter({ state: v.word, took });
  }
  const steps = $derived(
    graph.nodes.map((n) => {
      const latest = tasks.find((one) => one.key === n.id)?.latest;
      const kept = !latest || latest.state === "upstream_failed";
      return {
        key: n.id,
        ...stateIcon(kept ? undefined : n.state),
        line: wentText(n.id, n.state?.word ?? ""),
        href: latest ? address({ task: n.id }) : undefined,
      };
    }),
  );

  let more = $state(false);
  let title: HTMLElement | undefined = $state();
  /** The details are under the list, so they take the focus and the choice is seen. */
  async function choose(key: string) {
    // A step that has not started has nothing to open.
    if (!tasks.some((one) => one.key === key)) return;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- a resolved path with a query string
    await goto(address({ task: key }), { replace: true, reset: false });
    await tick();
    title?.focus();
  }
  /** A plain press on a step's row; a new tab still opens its address. */
  function pressed(e: MouseEvent) {
    const link = (e.target as Element).closest("a");
    if (!link || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const key = new URL(link.href).searchParams.get("task");
    if (!key) return;
    e.preventDefault();
    void choose(key);
  }
</script>

<div class="jb-steps">
  {#if version.isLoading}
    <Loading lines={3} />
  {:else}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
    <ul class="k-list" aria-label={m.stepsTitle()} onclick={pressed}>
      {#each steps as one (one.key)}
        <ListRow icon={one.icon} tone={one.tone} name={one.key} href={one.href} line={one.line} />
      {/each}
    </ul>
  {/if}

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
        {#if shown.ended_at && defined.find((d) => d.key === task.key)?.capture_result}
          <Lazy load={output} loading={Loading}>
            {#snippet children(RunOutput)}
              {#key `${of.task} ${of.pass}.${of.attempt}`}
                <RunOutput {of} />
              {/key}
            {/snippet}
          </Lazy>
        {/if}
      {:else}
        <p class="jb-quiet">{t.logNotStarted()}</p>
      {/if}
    </div>
  {/if}

  {#if graph.edges.length > 0 || rows.length > 1}
    <details class="jb-order" bind:open={more}>
      <summary>{t.orderTitle()}</summary>
      {#if more}
        {#if graph.edges.length > 0}
          <Graph {...graph} label={t.graphLabel()} nodeHead={t.graphHead()} selected={task?.key} onselect={choose} />
        {/if}
        {#if rows.length > 1}<Timeline {rows} label={t.timelineLabel()} {now} />{/if}
      {/if}
    </details>
  {/if}
</div>
