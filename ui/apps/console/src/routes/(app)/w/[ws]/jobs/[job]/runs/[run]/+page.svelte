<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Run, `/w/{ws}/jobs/{job}/runs/{run}`: named by its time. What broke comes first, with "Change this step" and
     "Repair" (on a phone they stay in reach above the menu); then its steps, with the chosen one's attempts, log and
     output. The job's runs stand in the section at the left, what it ran with in the one at the right. Cancel while it
     moves, "Run again" after one that went well. Both reads repeat while the run moves. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { tick } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { sameSession } from "#lib/person.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as runText from "#lib/i18n/gen/jobs-run.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { firstFailure, runStateView, runTook, stepOf, waitReasonText, type Run } from "#lib/jobs/model.ts";
  import { keepAnswer } from "#lib/jobs/answer.ts";
  import { jobQuery, runQuery } from "#lib/jobs/one.ts";
  import { runTasksQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import { atText, longText, nameText } from "#lib/jobs/when.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { pairSearch } from "#lib/jobs/pair.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  // The steps and the log: loaded beside the attempts, below what the run's state needs.
  const runSteps = () => import("#lib/jobs/RunSteps.svelte");
  // Only a failed run needs it, and only once its attempts are read.
  const runFailure = () => import("#lib/jobs/RunFailure.svelte");
  // Only a finished run needs it.
  const rerun = () => import("#lib/jobs/Rerun.svelte");
  const runList = () => import("#lib/jobs/RunList.svelte");
  const runDetails = () => import("#lib/jobs/RunDetails.svelte");

  const ws = $derived(page.params.ws ?? "");
  const jobName = $derived(page.params.job ?? "");
  const runId = $derived(page.params.run ?? "");
  const client = useQueryClient();
  const busy = (r: Run | null | undefined) => !!r && runStateView(r.state).busy;
  const run = createQuery(() => ({
    ...runQuery(ws, runId),
    refetchInterval: (q: { state: { data?: Run | null } }) => (busy(q.state.data) ? LIVE_POLL_MS : false),
  }));
  // Once the server says there is no such run (any more), nothing of what was read before stays (`runQuery`): not in the
  // head, nor in the sections beside the page.
  const missing = $derived(run.error instanceof ApiError && run.error.status === 404);
  const r = $derived(run.data ?? undefined);
  const tasks = createQuery(() => ({
    ...runTasksQuery(ws, runId, r),
    refetchInterval: () => (busy(run.data) ? LIVE_POLL_MS : false),
  }));
  const attempts = $derived(tasks.data ?? []);
  // While a repair runs, what broke before it is not the news; nor is it until the attempts of that repair are read.
  const failure = $derived(
    r && !busy(r) && runStateView(r.state).tone === "err" ? firstFailure(attempts, r.repair_pass) : undefined,
  );

  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), busy(r) ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });
  const time = (iso: string | null | undefined) => atText(iso, now, loc);

  const title = $derived(r ? nameText(r.queued_at, now, loc) || m.runPageTitle({ run: r.id }) : undefined);
  const lead = $derived.by(() => {
    if (!r) return undefined;
    const v = runStateView(r.state);
    if (v.state === "waiting" && r.wait_reason) return m.runWaiting({ reason: waitReasonText(r.wait_reason) });
    const took = v.tone === "ok" ? runTook(r, now) : undefined;
    return took === undefined ? undefined : m.runTookLead({ took: longText(took, loc) });
  });
  showSection("left", () => (r ? { label: m.tabRuns(), body: list } : undefined));
  showSection("right", () => (r ? { label: m.detailsTitle(), body: details, phone: true } : undefined));

  // On a phone the buttons of a run stay in reach at the bottom; else they stand with the error.
  const phone = new MediaQuery("(max-width: 767px)", false);
  const withError = $derived(failure !== undefined && !phone.current);
  /** The statement that failed, from 1, once the log says it. */
  let statement = $state<number>();
  /** The statement goes with the version it is counted in: another version may have others. */
  const editSearch = $derived.by(() => {
    if (!failure) return "";
    const at: Record<string, string> = { step: stepOf(failure.task_key) };
    if (statement) Object.assign(at, { version: r?.job_version, statement });
    return `?${new URLSearchParams(at)}`;
  });
  let repairable = $state(false);
  let repairAsked = $state(false);

  // What the last action on this run did, said in the status line; another run's page starts without one.
  type Said =
    | { run: string; what: "cancel" }
    | { run: string; what: "again"; started: string }
    | { run: string; what: "repair"; pass: number }
    | Replayed;
  type Replayed = { run: string; what: "replay"; started: string };
  let lastSaid = $state<Said>();
  const said = $derived(lastSaid?.run === runId ? lastSaid : undefined);
  let statusLine: HTMLElement | undefined = $state();
  /** After a dialog whose button may be gone: the status line takes the focus. An answer about a run that the page no
   *  longer shows says nothing here. */
  async function say(next: Said) {
    if (next.run !== runId) return;
    lastSaid = next;
    await tick();
    statusLine?.focus();
  }
  /** The run an action is for: the page can show another one before the answer comes. */
  type Of = { ws: string; run: Run };
  const cancel = createMutation(() => ({
    mutationFn: async (of: Of) =>
      body(await api.POST("/api/v1/w/{ws}/runs/{run}:cancel", { params: { path: { ws: of.ws, run: of.run.id } } })),
    onMutate: () => (lastSaid = undefined),
    onSuccess: (done: Run, of: Of) => {
      if (of.run.id === runId) lastSaid = { run: runId, what: "cancel" };
      void keepAnswer(client, jobKeys.run(of.ws, of.run.id), done);
    },
    onSettled: (_: Run | undefined, __: Error | null, of: Of) => {
      void client.invalidateQueries({ queryKey: jobKeys.runTasks(of.ws, of.run.id) });
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(of.ws, of.run.job_id) });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(of.ws) });
    },
  }));
  // The job as it is now, with the values this run had for the parameters the job still declares: the server refuses any
  // other, such as the `run.date` of a backfill. The same key until it is done (`retry-key.ts`), and the same values: the
  // first try may have started the run, whatever the job declares by now.
  const againKey = retryKey();
  let againAsked: { of: string; parameters: Record<string, string> } | undefined;
  const again = createMutation(() => ({
    mutationFn: async ({ ws, run }: Of) => {
      const same = sameSession();
      const of = JSON.stringify([ws, run.id]);
      if (againAsked?.of !== of) {
        const job = await client.fetchQuery({ ...jobQuery(ws, run.job_id), staleTime: 0 });
        const declared = job?.definition.parameters ?? {};
        const parameters = Object.fromEntries(
          Object.entries(run.parameters).filter(([name]) => Object.hasOwn(declared, name)),
        );
        // The read took time: another tab may have signed somebody else in.
        await same();
        againAsked = { of, parameters };
      }
      const { parameters } = againAsked;
      try {
        return body(
          await api.POST("/api/v1/w/{ws}/jobs/{job}:run", {
            params: { path: { ws, job: run.job_id } },
            body: Object.keys(parameters).length > 0 ? { parameters } : {},
            headers: againKey.headers([ws, run.id, parameters]),
          }),
        );
      } catch (error) {
        // The values themselves were refused, so no run came of them: the next try reads the job again.
        if (error instanceof ApiError && (error.status === 400 || error.status === 422)) againAsked = undefined;
        throw error;
      }
    },
    onMutate: () => (lastSaid = undefined),
    onSuccess: (next: Run, of: Of) => {
      againKey.done();
      againAsked = undefined;
      void say({ run: of.run.id, what: "again", started: next.id });
    },
    onSettled: (_: Run | undefined, __: Error | null, of: Of) => {
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(of.ws, of.run.job_id) });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(of.ws) });
    },
  }));
</script>

<svelte:head>
  <title
    >{title ?? m.runPageTitle({ run: runId })} · {r?.job_name ?? jobName} · {inWorkspace(
      ws,
    )}{frame.productName()}</title
  >
</svelte:head>
{#snippet badge()}
  {#if r}
    {@const v = runStateView(r.state)}
    <span class={badgeClass(v.tone)}>{v.word}</span>
  {/if}
{/snippet}
{#snippet list()}
  {#if r}
    {@const of = r}
    <Lazy load={runList} loading={Loading}>
      {#snippet children(RunList)}<RunList {ws} job={of.job_id} current={of.id} {now} />{/snippet}
    </Lazy>
  {/if}
{/snippet}
{#snippet details()}
  {#if r}
    {@const of = r}
    <Lazy load={runDetails} loading={Loading}>
      {#snippet children(RunDetails)}<RunDetails {ws} job={jobName} run={of} {now} />{/snippet}
    </Lazy>
  {/if}
{/snippet}
{#snippet repairButton()}
  {#if repairable}<button class="k-btn" onclick={() => (repairAsked = true)}>{m.repairRun()}</button>{/if}
{/snippet}
{#snippet editButton()}
  {#if r && r.job_version != null}
    <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
    <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/jobs/[job]/edit", { ws, job: r.job_id }) + editSearch}>
      {runText.changeStep()}
    </a>
    <!-- eslint-enable svelte/no-navigation-without-resolve -->
  {/if}
{/snippet}
{#snippet errorActions()}{@render editButton()}{@render repairButton()}{/snippet}
{#snippet actions()}
  {#if r}
    {@const v = runStateView(r.state)}
    {#if v.busy && v.state !== "cancelling"}
      <button class="k-btn k-btn--danger" disabled={cancel.isPending} onclick={() => cancel.mutate({ ws, run: r })}>
        {m.cancelRun()}
      </button>
    {/if}
    {#if r.job_version != null}
      <MoreMenu name={title ?? r.id}>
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
      {#if !v.busy && !withError}
        {@render repairButton()}
        {#if failure}
          {@render editButton()}
        {:else if v.tone === "ok"}
          <button class="k-btn" disabled={again.isPending} onclick={() => again.mutate({ ws, run: r })}>
            {m.runAgain()}
          </button>
        {/if}
      {/if}
    {/if}
  {/if}
{/snippet}
<div class="k-page">
  <PageHead
    title={missing ? m.runNotFoundTitle() : (title ?? m.runPageTitle({ run: runId }))}
    back={{ href: resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName }), label: r?.job_name ?? jobName }}
    {lead}
    badge={r && !failure && runStateView(r.state).tone !== "ok" ? badge : undefined}
    actions={r ? actions : undefined}
    bar={r !== undefined && (busy(r) || r.job_version != null)}
  />

  {#if run.isPending}
    <Loading lines={6} />
  {:else if missing}
    <Empty title={m.runNotFoundTitle()} body={m.runNotFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName })}>{r?.job_name ?? jobName}</a>
      {/snippet}
    </Empty>
  {:else if run.isError && !r}
    <ErrorState read error={run.error} onRetry={() => run.refetch()} />
  {:else if r}
    <!-- A refresh that failed says so and keeps the page: a repair may be open in it. -->
    {#if run.isError}<ErrorState read error={run.error} onRetry={() => run.refetch()} />{/if}
    <div role="status" tabindex="-1" bind:this={statusLine}>
      {#if said?.what === "cancel"}
        <p class="k-callout">{m.cancelAsked()}</p>
      {:else if said?.what === "repair"}
        <p class="k-callout">{m.repairQueued({ n: said.pass })}</p>
      {:else if said?.what === "again"}
        <p class="k-callout jb-said">
          {m.runAgainQueued()}
          <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run: said.started })}>
            {m.openRun()}
          </a>
        </p>
      {:else if said?.what === "replay"}
        <p class="k-callout jb-said">
          {m.replayQueued()}
          <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run: said.started })}>
            {m.replayOpen({ run: said.started })}
          </a>
        </p>
      {/if}
    </div>
    {#if again.isError && again.variables?.run.id === r.id}
      <ErrorState error={again.error} title={m.runAgainFailed()} />
    {/if}
    {#if cancel.isError && cancel.variables?.run.id === r.id}
      <ErrorState error={cancel.error} title={m.cancelFailed()} />
    {/if}

    {#if failure}
      {@const broke = failure}
      <Lazy load={runFailure} loading={Loading}>
        {#snippet children(RunFailure)}
          <RunFailure {ws} run={r.id} failure={broke} bind:statement actions={withError ? errorActions : undefined} />
        {/snippet}
      </Lazy>
    {/if}
    {#if r.job_version != null && !busy(r)}
      <Lazy load={rerun}>
        {#snippet children(Rerun)}
          {#key r.id}
            <Rerun
              {ws}
              run={r}
              attempts={tasks.isPlaceholderData ? undefined : tasks.data}
              bind:asked={repairAsked}
              bind:repairable
              onrepaired={(done) => say({ run: done.id, what: "repair", pass: done.repair_pass })}
              onreplayed={(next) => say({ run: runId, what: "replay", started: next.id })}
            />
          {/key}
        {/snippet}
      </Lazy>
    {/if}

    <section class="jb-part" aria-labelledby="jb-run-steps">
      <h2 id="jb-run-steps">{m.stepsTitle()}</h2>
      <Lazy load={runSteps} loading={Loading}>
        {#snippet children(RunSteps)}
          {#if tasks.isPending}
            <Loading lines={3} />
          {:else if tasks.isError}
            <ErrorState read error={tasks.error} onRetry={() => tasks.refetch()} />
          {:else if attempts.length === 0}
            <p class="jb-quiet">{m.noAttempts()}</p>
          {:else}
            {#key r.id}
              <RunSteps {ws} run={r} {attempts} explained={failure} over={!busy(r)} {now} {time} />
            {/key}
          {/if}
        {/snippet}
      </Lazy>
    </section>
  {/if}
</div>
