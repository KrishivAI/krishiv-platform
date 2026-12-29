<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Run, `/w/{ws}/jobs/{job}/runs/{run}`: the state, what broke, the run's facts, then its tasks with the chosen
     task's log, attempts, errors and queries. Cancel while it moves, Repair and Replay once it is over.
     Both reads repeat while the run moves. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { tick, untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    firstFailure,
    principalText,
    runStateView,
    runTook,
    triggerKindText,
    waitReasonText,
    type Run,
  } from "#lib/jobs/model.ts";
  import { runQuery, runTasksQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { pairSearch } from "#lib/jobs/pair.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import RunFailure from "#lib/jobs/RunFailure.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  // The tasks' graph, timeline and log: loaded beside the attempts, below what the run's state and facts need.
  const runTasks = () => import("#lib/jobs/RunTasks.svelte");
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
  const attempts = $derived(tasks.data ?? []);
  // While a repair runs, what broke before it is not the news; nor is it until the attempts of that repair are read.
  const failure = $derived(
    r && !busy(r) && runStateView(r.state).tone === "err" ? firstFailure(attempts, r.repair_pass) : undefined,
  );
  const missing = $derived(run.error instanceof ApiError && run.error.status === 404);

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

  function facts(r: Run) {
    const took = runTook(r, now);
    const trigger = triggerKindText(r.trigger_kind);
    return [
      { label: m.factStartedBy(), value: r.actor ? `${trigger}, ${principalText(r.actor)}` : trigger },
      { label: m.colVersion(), value: r.job_version == null ? m.factJobDeleted() : String(r.job_version) },
      { label: m.factStarted(), value: time(r.started_at) },
      ...(r.ended_at ? [{ label: m.factEnded(), value: time(r.ended_at) }] : []),
      { label: m.colTook(), value: took === undefined ? m.noValue() : durationText(took, loc) },
      // The server does not send a run's cost yet; null means a size that ran has no rate.
      ...(r.cost == null
        ? []
        : [{ label: m.factCost(), value: new Intl.NumberFormat(loc).format(r.cost), help: m.factCostHelp() }]),
    ];
  }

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
  <title>{m.runPageTitle({ run: runId })} · {r?.job_name ?? jobName} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>
{#snippet badge()}
  {#if r}
    {@const v = runStateView(r.state)}
    <span class={badgeClass(v.tone)}>{v.word}</span>
  {/if}
{/snippet}
{#snippet actions()}
  {#if r}
    {@const v = runStateView(r.state)}
    {#if v.busy && v.state !== "cancelling"}
      <button class="k-btn k-btn--danger" disabled={cancel.isPending} onclick={() => cancel.mutate()}>
        {m.cancelRun()}
      </button>
    {/if}
    {#if r.job_version != null}
      {#if !v.busy}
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
      <MoreMenu name={m.runPageTitle({ run: r.id })}>
        {#snippet items(close)}
          <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
          <a
            role="menuitem"
            href={resolve("/(app)/w/[ws]/jobs/[job]/compare", { ws, job: jobName }) + pairSearch(undefined, r.id)}
            onclick={close}
          >
            {m.compareRun()}
          </a>
          <!-- eslint-enable svelte/no-navigation-without-resolve -->
        {/snippet}
      </MoreMenu>
    {/if}
  {/if}
{/snippet}
<div class="k-page">
  <PageHead
    title={missing ? m.runNotFoundTitle() : m.runPageTitle({ run: r?.id ?? runId })}
    crumbs={[
      { href: resolve("/(app)/w/[ws]/jobs", { ws }), label: m.crumb() },
      { href: resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName }), label: r?.job_name ?? jobName },
    ]}
    badge={r ? badge : undefined}
    actions={r ? actions : undefined}
  />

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
    {@const waiting =
      r.wait_reason && runStateView(r.state).state === "waiting" ? waitReasonText(r.wait_reason) : undefined}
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
      <RunFailure {ws} run={r.id} job={r.job_version == null ? undefined : r.job_id} {failure} />
    {/if}
    <Facts items={facts(r)} />
    {#if waiting || r.repair_pass > 0 || r.replay_of || r.fire_time}
      <ul class="jb-facts">
        {#if waiting}<li>{m.runWaiting({ reason: waiting })}</li>{/if}
        {#if r.repair_pass > 0}<li>{m.runRepairPass({ n: r.repair_pass })}</li>{/if}
        {#if r.replay_of}
          <li>
            {m.replayOf()}
            <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run: r.replay_of })}>
              {r.replay_of}
            </a>
          </li>
        {/if}
        {#if r.fire_time}<li>{m.runFireTime({ time: time(r.fire_time) })}</li>{/if}
      </ul>
    {/if}

    <section aria-labelledby="jb-attempts-title">
      <h2 id="jb-attempts-title">{m.attemptsTitle()}</h2>
      <Lazy load={runTasks} loading={Loading}>
        {#snippet children(RunTasks)}
          {#if tasks.isPending}
            <Loading lines={3} />
          {:else if tasks.isError}
            <ErrorState read error={tasks.error} onRetry={() => tasks.refetch()} />
          {:else if attempts.length === 0}
            <p class="jb-quiet">{m.noAttempts()}</p>
          {:else}
            {#key r.id}
              <RunTasks {ws} run={r} {attempts} over={!busy(r)} {now} {time} {span} />
            {/key}
          {/if}
        {/snippet}
      </Lazy>
    </section>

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
  {/if}
</div>
