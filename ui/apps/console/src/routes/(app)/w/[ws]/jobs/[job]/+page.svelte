<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Job, `/w/{ws}/jobs/{job}`: when it runs next, Change, Run now and the "…" menu (Backfill, Pause or Resume); what broke
     its last run, its steps and its runs (`GET …/runs?job=`, read again while a run moves). The jobs stand in the section at
     the left, its settings in the one at the right. The settings lead to its other views, `?tab=`: `tasks`, `access` and
     `settings` (versions, the definition). Backfill shows once the server has it (`served.ts`). -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { isManaged } from "#lib/jobs/managed.ts";
  import { nextRun, runStateView, unscheduledText, type Job, type Run } from "#lib/jobs/model.ts";
  import { jobFiresQuery, jobQuery, jobRunsQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import { GRID_RUNS } from "#lib/jobs/run-view.ts";
  import { nextText } from "#lib/jobs/when.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { BACKFILL_SERVED } from "#lib/jobs/served.ts";
  import { loadPart } from "#lib/nav.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.job ?? "");
  const client = useQueryClient();
  const job = createQuery(() => jobQuery(ws, name));
  // Nothing read before stays once the server says there is no such job (any more), nor beside the page.
  const missing = $derived(job.error instanceof ApiError && job.error.status === 404);
  const j = $derived(missing ? undefined : job.data);
  // `job=` takes the job's id, so the fires wait for the job.
  const fires = createQuery(() => ({ ...jobFiresQuery(ws, j?.id ?? ""), enabled: j !== undefined }));
  const next = $derived(j && fires.data ? nextRun(j, fires.data.fires[0], fires.data.complete) : undefined);

  const runs = createInfiniteQuery(() => ({
    ...jobRunsQuery(ws, j?.id ?? ""),
    enabled: j !== undefined,
    refetchInterval: (q: { state: { data?: { pages: { items: Run[] }[] } } }) =>
      q.state.data?.pages.some((p) => p.items.some((r) => runStateView(r.state).busy)) ? LIVE_POLL_MS : false,
  }));
  const runList = $derived(runs.data?.pages.flatMap((p) => p.items) ?? []);

  const shareActions = () => import("#lib/share/ShareActions.svelte");
  // What the page opens with: its code is asked for with the page, not after the runs are read.
  const overview = () => import("#lib/jobs/JobOverview.svelte");
  void loadPart(overview).catch(() => undefined);
  const jobList = () => import("#lib/jobs/JobList.svelte");
  const jobSettings = () => import("#lib/jobs/JobSettings.svelte");
  const jobGrid = () => import("#lib/jobs/JobGrid.svelte");
  const jobTab = () => import("#lib/jobs/JobTab.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const runValues = () => import("#lib/jobs/RunValues.svelte");
  const backfill = () => import("#lib/jobs/Backfill.svelte");
  const backfills = () => import("#lib/jobs/Backfills.svelte");
  let backfilled = $state<number | undefined>();
  // The dialog's code is loaded at the first press. Each press mounts it anew, so one after a failed load tries again.
  let backfillPresses = $state(0);
  let backfillOpen = $state(false);

  // An address that opens the Share dialog belongs to the view that has its button.
  const tab = $derived(
    page.url.searchParams.get("share") === "1" ? "access" : openTab(page.url, ["runs", "tasks", "access", "settings"]),
  );
  const path = $derived(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: name }));
  const viewTitle = $derived(
    tab === "tasks" ? m.stepsTitle() : tab === "access" ? m.setWho() : tab === "settings" ? m.seeVersions() : undefined,
  );
  showSection("left", () => ({ label: m.title(), body: jobs }));
  showSection("right", () => (j ? { label: m.tabSettings(), body: settings, phone: true } : undefined));

  /** The list stands beside the page: no way back to it above the title. */
  const beside = new MediaQuery("(min-width: 1024px)", true);
  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  const lead = $derived.by(() => {
    if (!j) return undefined;
    if (j.paused) return m.pausedNote();
    if (next?.kind === "none") return unscheduledText(j.definition.triggers ?? []);
    if (next?.kind === "far") return m.headNextFar();
    if (next?.kind !== "at") return undefined;
    const time = nextText(next.at, next.zone, now, loc);
    return runs.data && runList.length === 0 ? m.runsFirst({ time }) : m.runsAgain({ time });
  });

  // Run now (the same key until it is done, `retry-key.ts`) and Pause or Resume; each says what failed.
  type Verb = "run" | "pause" | "resume";
  /** What is sent, and for which job: the page can show another one before the answer comes. */
  type Sent = { verb: Verb; ws: string; name: string; id: string; changed: Record<string, string>; shown?: string };
  let failed = $state<{ verb: Verb; error: unknown } | undefined>();
  let queued = $state<string | undefined>();
  // The parameters' values for one run, while Run now asks for them.
  let given = $state<Record<string, string> | undefined>();
  // The page stays when another job is chosen beside it: what was asked and said is about the job before.
  $effect.pre(() => {
    void [ws, name];
    untrack(() => {
      failed = queued = given = backfilled = undefined;
      backfillOpen = false;
    });
  });
  const isShown = (sent: Sent) => sent.ws === ws && sent.name === name;
  /** The last run asked for: the same values once more are the same write, whatever the job's own are by now, since the
   *  first try may have started the run. */
  let asked: { of: string; changed: Record<string, string> } | undefined;
  function send(verb: Verb, of: Job) {
    if (verb !== "run") return act.mutate({ verb, ws, name, id: of.id, changed: {} });
    const values = JSON.stringify([ws, of.id, given]);
    if (asked?.of !== values) {
      // Only the values that differ from the job's: the rest stay its defaults.
      const defaults = of.definition.parameters ?? {};
      const changed = Object.entries(given ?? {}).filter(([k, v]) => v !== defaults[k]);
      asked = { of: values, changed: Object.fromEntries(changed) };
    }
    act.mutate({ verb, ws, name, id: of.id, changed: asked.changed, shown: values });
  }
  function runNow(of: Job) {
    const defaults = of.definition.parameters ?? {};
    if (Object.keys(defaults).length === 0) send("run", of);
    else given = given ? undefined : { ...defaults };
  }
  const runKey = retryKey();
  const act = createMutation(() => ({
    mutationFn: async ({ verb, changed, shown, ...of }: Sent): Promise<{ run?: Run; job?: Job }> => {
      const params = { params: { path: { ws: of.ws, job: of.name } } };
      if (verb === "run") {
        return {
          run: body(
            await api.POST("/api/v1/w/{ws}/jobs/{job}:run", {
              ...params,
              body: Object.keys(changed).length > 0 ? { parameters: changed } : {},
              // The values as the person saw them: with others the run is another one, also when nothing of them is
              // sent because they are the job's own by now.
              headers: runKey.headers([shown, changed]),
            }),
          ),
        };
      }
      const answer =
        verb === "pause"
          ? await api.POST("/api/v1/w/{ws}/jobs/{job}:pause", params)
          : await api.POST("/api/v1/w/{ws}/jobs/{job}:resume", params);
      return { job: body(answer) };
    },
    onMutate: () => {
      failed = undefined;
      queued = undefined;
    },
    onSuccess: (done: { run?: Run; job?: Job }, sent: Sent) => {
      if (done.job) client.setQueryData(jobKeys.job(sent.ws, sent.name), done.job);
      if (!done.run) return;
      runKey.done();
      asked = undefined;
      if (!isShown(sent)) return;
      queued = done.run.id;
      given = undefined;
    },
    onError: (error: Error, sent: Sent) => {
      // The values themselves were refused, so no run came of them.
      if (error instanceof ApiError && (error.status === 400 || error.status === 422)) asked = undefined;
      if (isShown(sent)) failed = { verb: sent.verb, error };
    },
    onSettled: (_: { run?: Run; job?: Job } | undefined, __: Error | null, sent: Sent) => {
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(sent.ws, sent.id) });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(sent.ws) });
    },
  }));
  const failedTitle = (verb: Verb) =>
    verb === "run" ? m.runFailed() : verb === "pause" ? m.pauseFailed() : m.resumeFailed();
</script>

<svelte:head><title>{j?.name ?? name} · {m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
{#snippet badge()}
  {#if j?.paused}<span class="k-badge">{m.paused()}</span>{/if}
  {#if j && isManaged(j)}<span class="k-badge">{m.managed()}</span>{/if}
{/snippet}

{#snippet jobs()}
  <Lazy load={jobList} loading={Loading}>
    {#snippet children(JobList)}<JobList {ws} current={name} />{/snippet}
  </Lazy>
{/snippet}

{#snippet settings()}
  {#if j}
    {@const shown = j}
    <Lazy load={jobSettings} loading={Loading}>
      {#snippet children(JobSettings)}<JobSettings job={shown} view={(to) => `${path}?tab=${to}`} />{/snippet}
    </Lazy>
  {/if}
{/snippet}

{#snippet actions()}
  {#if j}
    <MoreMenu name={j.name}>
      {#snippet items(close)}
        {#if BACKFILL_SERVED}
          <button
            role="menuitem"
            onclick={() => {
              close();
              backfillPresses++;
              backfillOpen = true;
            }}
          >
            {m.backfill()}
          </button>
        {/if}
        <button
          role="menuitem"
          disabled={act.isPending}
          onclick={() => {
            close();
            send(j.paused ? "resume" : "pause", j);
          }}
        >
          {j.paused ? m.resume() : m.pause()}
        </button>
      {/snippet}
    </MoreMenu>
    <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/[job]/edit", { ws, job: j.id })}>{m.editJob()}</a>
    <button class="k-btn k-btn--primary" disabled={act.isPending} onclick={() => runNow(j)}>
      {m.runNow()}
    </button>
  {/if}
{/snippet}

{#snippet sharing()}
  {#if j}
    {@const shown = j}
    <Lazy load={shareActions}>
      {#snippet children(ShareActions)}
        <ShareActions {ws} object={`job/${shown.id}`} name={shown.name} />
      {/snippet}
    </Lazy>
  {/if}
{/snippet}

<div class="k-page">
  {#if j && viewTitle}
    <PageHead title={viewTitle} back={{ href: path, label: j.name }} actions={tab === "access" ? sharing : undefined} />
  {:else}
    <PageHead
      title={missing ? m.notFoundTitle() : (j?.name ?? name)}
      back={beside.current ? undefined : { href: resolve("/(app)/w/[ws]/jobs", { ws }), label: m.crumb() }}
      {lead}
      {badge}
      {actions}
      bar
    />
  {/if}
  {#if j && backfillPresses > 0}
    {#key backfillPresses}
      <Lazy load={backfill}>
        {#snippet children(Backfill)}
          <Backfill bind:open={backfillOpen} {ws} job={j} onstarted={(n) => (backfilled = n)} />
        {/snippet}
      </Lazy>
    {/key}
  {/if}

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
    {#if given}
      {@const defaults = given}
      <Lazy load={runValues}>
        {#snippet children(RunValues)}
          <RunValues
            {defaults}
            busy={act.isPending}
            onrun={(values) => {
              given = values;
              send("run", j);
            }}
          />
        {/snippet}
      </Lazy>
    {/if}
    <div role="status">
      {#if queued}
        <p class="k-callout jb-said">
          {m.runAgainQueued()}
          <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: name, run: queued })}>{m.openRun()}</a>
        </p>
      {/if}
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

    {#if tab === "runs"}
      {#if runs.isPending}
        <Loading lines={4} />
      {:else if runs.isError}
        <ErrorState read error={runs.error} onRetry={() => runs.refetch()} />
      {:else}
        <Lazy load={overview} loading={Loading}>
          {#snippet children(JobOverview)}
            {#key j.id}
              <JobOverview
                {ws}
                job={j}
                runs={runList}
                {now}
                more={runs.hasNextPage
                  ? { busy: runs.isFetchingNextPage, read: () => void runs.fetchNextPage() }
                  : undefined}
              />
            {/key}
          {/snippet}
        </Lazy>
      {/if}
    {:else if tab === "access"}
      <Lazy load={accessTab} loading={Loading}>
        {#snippet children(AccessTab)}
          <AccessTab {ws} object="job/{j.id}" name={j.name} />
        {/snippet}
      </Lazy>
    {:else}
      {@const other = tab === "tasks" ? "tasks" : "settings"}
      <Lazy load={jobTab} loading={Loading}>
        {#snippet children(JobTab)}
          <JobTab {ws} {name} job={j} tab={other} {now} />
        {/snippet}
      </Lazy>
      <!-- Which step failed in which run; with one step the list of runs says the same. -->
      {#if tab === "tasks" && runList.length > 0 && j.definition.tasks.length > 1}
        <Lazy load={jobGrid} loading={Loading}>
          {#snippet children(JobGrid)}
            <JobGrid
              {ws}
              job={j.id}
              tasks={j.definition.tasks.map((task) => task.key)}
              runs={runList.slice(0, GRID_RUNS)}
              {now}
            />
          {/snippet}
        </Lazy>
      {/if}
    {/if}
  {/if}
</div>
