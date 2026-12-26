<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Run, `/w/{ws}/jobs/{job}/runs/{run}`: failure
     first (the failed task, its attempt and error class), then the run's facts (state, why it waits, version, trigger,
     times), Cancel while it moves, Repair and Replay once it is over, and the task attempts of each repair pass with
     each SQL task's queries linked to the Query page. Both reads repeat while the run moves. Logs and the timeline
     come with their routes. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { tick, untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    attemptStateView,
    firstFailure,
    orderedAttempts,
    principalText,
    runStateView,
    runTook,
    triggerKindText,
    waitReasonText,
    type Run,
  } from "#lib/jobs/model.ts";
  import { runQuery, runTasksQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/started.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { pairSearch } from "#lib/jobs/pair.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  // Only a finished run needs it.
  const rerun = () => import("#lib/jobs/Rerun.svelte");

  const ws = $derived(page.params.ws ?? "");
  const jobName = $derived(page.params.job ?? "");
  const runId = $derived(page.params.run ?? "");
  const client = useQueryClient();
  const busy = (r: Run | undefined) => r !== undefined && runStateView(r.state).busy;
  const run = createQuery(() => ({
    ...runQuery(ws, runId),
    refetchInterval: (q: { state: { data?: Run } }) => (busy(q.state.data) ? LIVE_POLL_MS : false),
  }));
  const r = $derived(run.data);
  const tasks = createQuery(() => ({
    ...runTasksQuery(ws, runId),
    refetchInterval: () => (busy(run.data) ? LIVE_POLL_MS : false),
  }));
  // The run and its attempts are read apart: once the run is read as ended, the attempts are read once more, since
  // the last read may be from before that.
  const ended = $derived(r !== undefined && !busy(r) ? `${r.id} ${r.repair_pass}` : undefined);
  $effect(() => {
    if (ended) untrack(() => void tasks.refetch());
  });
  const attempts = $derived(orderedAttempts(tasks.data ?? []));
  const failure = $derived(firstFailure(attempts));
  const missing = $derived(run.error instanceof ApiError && run.error.status === 404);
  const passes = $derived([...new Set(attempts.map((a) => a.repair_pass))]);

  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), busy(r) ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });
  const time = (iso: string | null | undefined) => (iso ? startedText(iso, now, loc) : m.noValue());
  const span = (from: string | null | undefined, to: string | null | undefined) => {
    if (!from) return m.noValue();
    const ms = (to ? Date.parse(to) : now) - Date.parse(from);
    return Number.isFinite(ms) ? durationText(Math.max(0, ms), loc) : m.noValue();
  };

  // What the last action on this run did, said in the status line; another run's page starts without one.
  type Said = { run: string; what: "cancel" } | { run: string; what: "repair"; pass: number } | Replayed;
  type Replayed = { run: string; what: "replay"; started: string };
  let lastSaid = $state<Said>();
  const said = $derived(lastSaid?.run === runId ? lastSaid : undefined);
  let statusLine: HTMLElement | undefined = $state();
  /** After a dialog whose button may be gone: the status line takes the focus. */
  async function say(next: Said) {
    lastSaid = next;
    await tick();
    statusLine?.focus();
  }
  const cancel = createMutation(() => ({
    mutationFn: async () =>
      body(await api.POST("/api/v1/w/{ws}/runs/{run}:cancel", { params: { path: { ws, run: runId } } })),
    onMutate: () => (lastSaid = undefined),
    onSuccess: (done: Run) => {
      lastSaid = { run: done.id, what: "cancel" };
      client.setQueryData(jobKeys.run(ws, runId), done);
    },
    onSettled: () => {
      void client.invalidateQueries({ queryKey: jobKeys.runTasks(ws, runId) });
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(ws, r?.job_id ?? jobName) });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
    },
  }));
</script>

<svelte:head>
  <title>{m.runPageTitle({ run: runId })} · {r?.job_name ?? jobName} · {ws} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.crumb()}</a>
    <span aria-hidden="true">/</span>
    <a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName })}>{r?.job_name ?? jobName}</a>
    <span aria-hidden="true">/</span>
    <span>{runId}</span>
  </nav>

  {#if run.isPending}
    <Loading lines={6} />
  {:else if missing}
    <Empty title={m.runNotFoundTitle()} body={m.runNotFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName })}>{r?.job_name ?? jobName}</a>
      {/snippet}
    </Empty>
  {:else if run.isError}
    <ErrorState read error={run.error} onRetry={() => run.refetch()} />
  {:else if r}
    {@const v = runStateView(r.state)}
    {@const took = runTook(r, now)}
    <div class="k-page-head">
      <div>
        <h1>{m.runPageTitle({ run: r.id })}</h1>
        <p class="sub qy-head-line">
          <span class={badgeClass(v.tone)}>{v.word}</span>
          <span>
            {r.job_version == null
              ? m.runHeadDeleted({ job: r.job_name, trigger: triggerKindText(r.trigger_kind) })
              : m.runHead({ job: r.job_name, n: r.job_version, trigger: triggerKindText(r.trigger_kind) })}
          </span>
          {#if r.repair_pass > 0}<span>{m.runRepairPass({ n: r.repair_pass })}</span>{/if}
        </p>
      </div>
      <div class="actions">
        {#if v.busy && v.state !== "cancelling"}
          <button class="k-btn k-btn--danger" disabled={cancel.isPending} onclick={() => cancel.mutate()}>
            {m.cancelRun()}
          </button>
        {/if}
        {#if r.job_version != null}
          <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
          <a
            class="k-btn"
            href={resolve("/(app)/w/[ws]/jobs/[job]/compare", { ws, job: jobName }) + pairSearch(undefined, r.id)}
          >
            {m.compareRun()}
          </a>
          <!-- eslint-enable svelte/no-navigation-without-resolve -->
        {/if}
        {#if !v.busy && r.job_version != null}
          <Lazy load={rerun}>
            {#snippet children(Rerun)}
              {#key r.id}
                <Rerun
                  {ws}
                  run={r}
                  attempts={tasks.data}
                  onrepaired={(done) => say({ run: done.id, what: "repair", pass: done.repair_pass })}
                  onreplayed={(next) => say({ run: runId, what: "replay", started: next.id })}
                />
              {/key}
            {/snippet}
          </Lazy>
        {/if}
      </div>
    </div>
    <div role="status" tabindex="-1" bind:this={statusLine}>
      {#if said?.what === "cancel"}
        <p class="k-callout">{m.cancelAsked()}</p>
      {:else if said?.what === "repair"}
        <p class="k-callout">{m.repairQueued({ n: said.pass })}</p>
      {:else if said?.what === "replay"}
        <p class="k-callout jb-said">
          {m.replayQueued()}
          <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run: said.started })}>
            {m.replayOpen({ run: said.started })}
          </a>
        </p>
      {/if}
    </div>
    {#if cancel.isError}<ErrorState error={cancel.error} title={m.cancelFailed()} />{/if}

    {#if failure}
      <section class="jb-failure" aria-labelledby="jb-failure-title">
        <h2 id="jb-failure-title">{m.failureTitle()}</h2>
        <p>
          <strong>{m.failureTask({ task: failure.task_key, attempt: failure.attempt })}</strong>
          <span class={badgeClass(attemptStateView(failure.state).tone)}>{attemptStateView(failure.state).word}</span>
        </p>
        {#if failure.error_class}
          <p><code class="qy-error">{failure.error_class}</code></p>
        {:else}
          <p class="jb-quiet">{m.failureNoClass()}</p>
        {/if}
        {#if failure.query_ids.length > 0}
          {@const q = failure.query_ids[failure.query_ids.length - 1] ?? ""}
          <p>
            <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q })}>
              {m.queryLink({ n: failure.query_ids.length })}
            </a>
          </p>
        {/if}
      </section>
    {/if}

    <ul class="jb-facts">
      {#if r.wait_reason && v.state === "waiting"}<li>
          {m.runWaiting({ reason: waitReasonText(r.wait_reason) })}
        </li>{/if}
      {#if r.replay_of}
        <li>
          {m.replayOf()}
          <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run: r.replay_of })}>
            {r.replay_of}
          </a>
        </li>
      {/if}
      {#if r.actor}<li>{m.runActor({ who: principalText(r.actor) })}</li>{/if}
      {#if r.fire_time}<li>{m.runFireTime({ time: time(r.fire_time) })}</li>{/if}
      {#if r.started_at}<li>{m.runStarted({ time: time(r.started_at) })}</li>{/if}
      {#if r.ended_at}<li>{m.runEnded({ time: time(r.ended_at) })}</li>{/if}
      {#if took !== undefined}<li>{m.runTookLine({ took: durationText(took, loc) })}</li>{/if}
      <!-- The server does not send a run's cost yet; null means a size that ran has no rate. -->
      {#if r.cost != null}
        <li>{m.runCostLine({ cost: new Intl.NumberFormat(loc).format(r.cost) })}</li>
      {/if}
    </ul>

    {#if Object.keys(r.parameters).length > 0}
      <section aria-labelledby="jb-params-title">
        <h2 id="jb-params-title">{m.runParamsTitle()}</h2>
        <dl class="jb-params">
          {#each Object.entries(r.parameters).sort(([a], [b]) => a.localeCompare(b)) as [k, val] (k)}
            <dt><code>{k}</code></dt>
            <dd><code>{val}</code></dd>
          {/each}
        </dl>
      </section>
    {/if}

    <section aria-labelledby="jb-attempts-title">
      <h2 id="jb-attempts-title">{m.attemptsTitle()}</h2>
      {#if tasks.isPending}
        <Loading lines={3} />
      {:else if tasks.isError}
        <ErrorState read error={tasks.error} onRetry={() => tasks.refetch()} />
      {:else if attempts.length === 0}
        <p class="jb-quiet">{m.noAttempts()}</p>
      {:else}
        {#each passes as pass (pass)}
          {#if passes.length > 1}<h3 class="jb-pass">{m.runRepairPass({ n: pass })}</h3>{/if}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.attemptsLabel()}>
            <table class="k-grid k-grid--cards">
              <thead>
                <tr>
                  <th>{m.colTask()}</th>
                  <th>{m.colAttempt()}</th>
                  <th>{m.colState()}</th>
                  <th>{m.colTook()}</th>
                  <th>{m.colQueries()}</th>
                  <th>{m.colError()}</th>
                </tr>
              </thead>
              <tbody>
                {#each attempts.filter((a) => a.repair_pass === pass) as a (`${a.task_key}-${a.attempt}`)}
                  {@const av = attemptStateView(a.state)}
                  <tr>
                    <td class="lead" data-label={m.colTask()}>{a.task_key}</td>
                    <td data-label={m.colAttempt()}>{a.attempt}</td>
                    <td data-label={m.colState()}>
                      <span class={badgeClass(av.tone)}>{av.word}</span>
                      {#if a.replayed}<div class="jb-quiet">{m.attemptReplayed()}</div>{/if}
                    </td>
                    <td data-label={m.colTook()}>{span(a.started_at, a.ended_at)}</td>
                    <td data-label={m.colQueries()}>
                      {#each a.query_ids as q, i (q)}
                        <a class="jb-query" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q })}>
                          {m.queryLink({ n: i + 1 })}
                        </a>
                      {:else}
                        {m.noValue()}
                      {/each}
                    </td>
                    <td class="jb-error" data-label={m.colError()}>
                      {#if a.error_class}<code class="qy-error">{a.error_class}</code>{:else}{m.noValue()}{/if}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/each}
      {/if}
    </section>
    <p class="jb-quiet">{m.logsLater()}</p>
  {/if}
</div>
