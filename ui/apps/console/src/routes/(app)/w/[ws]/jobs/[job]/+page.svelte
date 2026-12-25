<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Job, `/w/{ws}/jobs/{job}`: the header with the
     last run, the schedule, who it runs as and the version, Run now and Pause or Resume; tabs Runs (`GET …/runs?job=`,
     read again while a run moves), Tasks, Triggers, Versions and Code (the definition, with Copy and Download from
     the page's own data). Backfill and the progress of open backfills show once the server has them (`served.ts`).
     Share comes later. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { isManaged } from "#lib/jobs/managed.ts";
  import { lastRun, nextRun, principalText, runStateView, type Job, type Run } from "#lib/jobs/model.ts";
  import { jobFiresQuery, jobQuery, jobRunsQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/model.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { BACKFILL_SERVED } from "#lib/jobs/served.ts";
  import { loadPart } from "#lib/nav.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.job ?? "");
  const client = useQueryClient();
  const job = createQuery(() => jobQuery(ws, name));
  const j = $derived(job.data);
  // `job=` takes the job's id, so the fires wait for the job.
  const fires = createQuery(() => ({ ...jobFiresQuery(ws, j?.id ?? ""), enabled: j !== undefined }));
  const next = $derived(j && fires.data ? nextRun(j, fires.data.fires[0], fires.data.complete) : undefined);
  const missing = $derived(job.error instanceof ApiError && job.error.status === 404);

  const runs = createInfiniteQuery(() => ({
    ...jobRunsQuery(ws, j?.id ?? ""),
    enabled: j !== undefined,
    refetchInterval: (q: { state: { data?: { pages: { items: Run[] }[] } } }) =>
      q.state.data?.pages.some((p) => p.items.some((r) => runStateView(r.state).busy)) ? LIVE_POLL_MS : false,
  }));
  const runList = $derived(runs.data?.pages.flatMap((p) => p.items) ?? []);

  const shareActions = () => import("#lib/share/ShareActions.svelte");
  // The first tab: its code is asked for with the page, not after the runs are read.
  const jobRuns = () => import("#lib/jobs/JobRuns.svelte");
  void loadPart(jobRuns).catch(() => undefined);
  const jobTab = () => import("#lib/jobs/JobTab.svelte");
  const runValues = () => import("#lib/jobs/RunValues.svelte");
  const backfill = () => import("#lib/jobs/Backfill.svelte");
  const backfills = () => import("#lib/jobs/Backfills.svelte");
  let backfilled = $state<number | undefined>();

  const TABS = ["runs", "tasks", "triggers", "versions", "code"] as const;
  type Tab = (typeof TABS)[number];
  let tab = $state<Tab>("runs");
  const tabEls: Partial<Record<Tab, HTMLButtonElement>> = {};
  const tabName: Record<Tab, () => string> = {
    runs: m.tabRuns,
    tasks: m.tabTasks,
    triggers: m.tabTriggers,
    versions: m.tabVersions,
    code: m.tabCode,
  };

  function onTabKey(e: KeyboardEvent) {
    const i = TABS.indexOf(tab);
    const to: Record<string, Tab | undefined> = {
      ArrowRight: TABS[(i + 1) % TABS.length],
      ArrowLeft: TABS[(i + TABS.length - 1) % TABS.length],
      Home: TABS[0],
      End: TABS[TABS.length - 1],
    };
    const next = to[e.key];
    if (!next) return;
    e.preventDefault();
    tab = next;
    tabEls[next]?.focus();
  }

  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  const time = (iso: string | null | undefined) => (iso ? startedText(iso, now, loc) : m.noValue());

  // Run now (an Idempotency-Key, the client adds it) and Pause or Resume; each says what failed.
  type Verb = "run" | "pause" | "resume";
  let failed = $state<{ verb: Verb; error: unknown } | undefined>();
  let queued = $state<string | undefined>();
  // The parameters' values for one run, while Run now asks for them.
  let given = $state<Record<string, string> | undefined>();
  function runNow(job: Job) {
    const defaults = job.definition.parameters ?? {};
    if (Object.keys(defaults).length === 0) act.mutate("run");
    else given = given ? undefined : { ...defaults };
  }
  const act = createMutation(() => ({
    mutationFn: async (verb: Verb): Promise<{ verb: Verb; run?: Run; job?: Job }> => {
      // Only the values that differ from the job's: the rest stay its defaults.
      const defaults = j?.definition.parameters ?? {};
      const changed = Object.entries(given ?? {}).filter(([k, v]) => v !== defaults[k]);
      const params = { params: { path: { ws, job: name } } };
      if (verb === "run") {
        return {
          verb,
          run: body(
            await api.POST("/api/v1/w/{ws}/jobs/{job}:run", {
              ...params,
              body: changed.length > 0 ? { parameters: Object.fromEntries(changed) } : {},
            }),
          ),
        };
      }
      const answer =
        verb === "pause"
          ? await api.POST("/api/v1/w/{ws}/jobs/{job}:pause", params)
          : await api.POST("/api/v1/w/{ws}/jobs/{job}:resume", params);
      return { verb, job: body(answer) };
    },
    onMutate: () => {
      failed = undefined;
      queued = undefined;
    },
    onSuccess: (done: { verb: Verb; run?: Run; job?: Job }) => {
      if (done.run) {
        queued = done.run.id;
        given = undefined;
      }
      if (done.job) client.setQueryData(jobKeys.job(ws, name), done.job);
    },
    onError: (error: unknown, verb: Verb) => (failed = { verb, error }),
    onSettled: () => {
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(ws, j?.id ?? "") });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
    },
  }));
  const failedTitle = (verb: Verb) =>
    verb === "run" ? m.runFailed() : verb === "pause" ? m.pauseFailed() : m.resumeFailed();
</script>

<svelte:head><title>{j?.name ?? name} · {m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.crumb()}</a>
    <span aria-hidden="true">/</span>
    <span>{j?.name ?? name}</span>
  </nav>

  {#if job.isPending}
    <Loading lines={6} />
  {:else if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if job.isError}
    <ErrorState read error={job.error} onRetry={() => job.refetch()} />
  {:else if j}
    {@const last = runList[0] ?? lastRun(j)}
    <div class="k-page-head">
      <div>
        <h1>{j.name}</h1>
        <p class="sub qy-head-line">
          {#if j.paused}<span class="k-badge">{m.paused()}</span>{/if}
          {#if isManaged(j)}<span class="k-badge">{m.managed()}</span>{/if}
          {#if last}
            {@const v = runStateView(last.state)}
            <span class={badgeClass(v.tone)}>{v.word}</span>
          {/if}
          <span>{m.headRunsAs({ who: principalText(j.run_as) })}</span>
          <span>{m.headVersion({ n: j.current_version })}</span>
          {#if next?.kind === "at"}<span>{m.headNext({ time: time(next.at) })}</span>
          {:else if next?.kind === "far"}<span>{m.headNextFar()}</span>{/if}
        </p>
      </div>
      <div class="actions">
        <button class="k-btn k-btn--primary" disabled={act.isPending} onclick={() => runNow(j)}>
          {m.runNow()}
        </button>
        {#if j.paused}
          <button class="k-btn" disabled={act.isPending} onclick={() => act.mutate("resume")}>{m.resume()}</button>
        {:else}
          <button class="k-btn" disabled={act.isPending} onclick={() => act.mutate("pause")}>{m.pause()}</button>
        {/if}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/[job]/edit", { ws, job: j.id })}>{m.editJob()}</a>
        <Lazy load={shareActions}>
          {#snippet children(ShareActions)}
            <ShareActions {ws} object={`job/${j.id}`} name={j.name} />
          {/snippet}
        </Lazy>
        {#if BACKFILL_SERVED}
          <Lazy load={backfill}>
            {#snippet children(Backfill)}
              <Backfill {ws} job={j} onstarted={(n) => (backfilled = n)} />
            {/snippet}
          </Lazy>
        {/if}
      </div>
    </div>
    {#if given}
      {@const defaults = given}
      <Lazy load={runValues}>
        {#snippet children(RunValues)}
          <RunValues
            {defaults}
            busy={act.isPending}
            onrun={(values) => {
              given = values;
              act.mutate("run");
            }}
          />
        {/snippet}
      </Lazy>
    {/if}
    <div role="status">
      {#if queued}<p class="k-callout">{m.runQueued({ run: queued })}</p>{/if}
      {#if backfilled !== undefined}<p class="k-callout">{m.backfillStarted({ count: backfilled })}</p>{/if}
    </div>
    {#if failed}
      <ErrorState error={failed.error} title={failedTitle(failed.verb)} />
    {/if}

    {#if BACKFILL_SERVED}
      <Lazy load={backfills}>
        {#snippet children(Backfills)}
          {#key j.id}<Backfills {ws} job={j.id} {now} />{/key}
        {/snippet}
      </Lazy>
    {/if}

    <div class="k-tabs jb-tabs" role="tablist" aria-label={m.tabsLabel()} tabindex="-1" onkeydown={onTabKey}>
      {#each TABS as t (t)}
        <button
          bind:this={tabEls[t]}
          id="jb-tab-{t}"
          role="tab"
          class="k-tab"
          aria-selected={tab === t}
          aria-controls="jb-panel-{t}"
          tabindex={tab === t ? 0 : -1}
          onclick={() => (tab = t)}
        >
          {tabName[t]()}
        </button>
      {/each}
    </div>

    <div id="jb-panel-{tab}" role="tabpanel" aria-labelledby="jb-tab-{tab}" class="qy-panel">
      {#if tab === "runs"}
        {#if runs.isPending}
          <Loading lines={4} />
        {:else if runs.isError}
          <ErrorState read error={runs.error} onRetry={() => runs.refetch()} />
        {:else}
          <Lazy load={jobRuns} loading={Loading}>
            {#snippet children(JobRuns)}
              <JobRuns
                {ws}
                job={j.id}
                runs={runList}
                {now}
                more={runs.hasNextPage
                  ? { busy: runs.isFetchingNextPage, read: () => void runs.fetchNextPage() }
                  : undefined}
              />
            {/snippet}
          </Lazy>
        {/if}
      {:else}
        {@const other = tab}
        <Lazy load={jobTab} loading={Loading}>
          {#snippet children(JobTab)}
            <JobTab {ws} {name} job={j} tab={other} {now} />
          {/snippet}
        </Lazy>
      {/if}
    </div>
  {/if}
</div>
