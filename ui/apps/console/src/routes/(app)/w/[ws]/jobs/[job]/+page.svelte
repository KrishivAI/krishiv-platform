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
  import { durationText } from "#lib/format.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { isManaged } from "#lib/jobs/managed.ts";
  import {
    definitionText,
    lastRun,
    nextRun,
    principalText,
    runStateView,
    runTook,
    triggerKindText,
    triggerText,
    type Job,
    type Run,
  } from "#lib/jobs/model.ts";
  import { jobFiresQuery, jobQuery, jobRunsQuery, jobVersionsQuery } from "#lib/jobs/queries.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/model.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { BACKFILL_SERVED } from "#lib/jobs/served.ts";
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
  const versions = createInfiniteQuery(() => jobVersionsQuery(ws, name, tab === "versions"));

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
  const took = (r: Run) => {
    const ms = runTook(r, now);
    return ms === undefined ? m.noValue() : durationText(ms, loc);
  };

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

  let copied = $state(false);
  async function copy(text: string) {
    await navigator.clipboard.writeText(text);
    copied = true;
  }
  function download(job: Job) {
    const url = URL.createObjectURL(new Blob([definitionText(job)], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `${job.name}.json`;
    a.click();
    URL.revokeObjectURL(url);
  }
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
      {@const values = given}
      <form
        class="k-panel k-panel-body stack jb-form"
        aria-label={m.runParamsForm()}
        onsubmit={(e) => {
          e.preventDefault();
          act.mutate("run");
        }}
      >
        {#each Object.keys(values) as k (k)}
          <label class="k-field"><code>{k}</code><input class="k-input mono" bind:value={values[k]} /></label>
        {/each}
        <div><button class="k-btn k-btn--primary" disabled={act.isPending}>{m.startRun()}</button></div>
      </form>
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
        {:else if runList.length === 0}
          <Empty title={m.noRunsTitle()} body={m.noRunsBody()} icon="jobs" />
        {:else}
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
                {#each runList as r (r.id)}
                  {@const v = runStateView(r.state)}
                  <tr>
                    <td class="lead" data-label={m.colRun()}>
                      <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: j.id, run: r.id })}>{r.id}</a>
                    </td>
                    <td data-label={m.colState()}><span class={badgeClass(v.tone)}>{v.word}</span></td>
                    <td data-label={m.colTrigger()}>{triggerKindText(r.trigger_kind)}</td>
                    <td data-label={m.colQueued()}>{time(r.queued_at)}</td>
                    <td data-label={m.colTook()}>{took(r)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
            {#if runs.hasNextPage}
              <div class="k-grid-foot">
                <button class="k-btn k-btn--sm" disabled={runs.isFetchingNextPage} onclick={() => runs.fetchNextPage()}>
                  {m.showMore()}
                </button>
              </div>
            {/if}
          </div>
        {/if}
      {:else if tab === "tasks"}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.tasksLabel()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colTask()}</th>
                <th>{m.colKind()}</th>
                <th>{m.colAfter()}</th>
                <th>{m.colRetries()}</th>
                <th>{m.colTimeout()}</th>
              </tr>
            </thead>
            <tbody>
              {#each j.definition.tasks as t (t.key)}
                <tr>
                  <td class="lead" data-label={m.colTask()}>
                    <span class="jb-name">{t.key}</span>
                    {#if t.kind === "python" && t.file}<span class="jb-quiet">{t.file}</span>{/if}
                    {#if t.kind === "condition" && t.expression}<span class="jb-quiet mono">{t.expression}</span>{/if}
                    {#if t.kind === "run_job" && t.job}<span class="jb-quiet mono">{t.job}</span>{/if}
                    {#if t.kind === "sql"}
                      <span class="jb-quiet">{m.statementsLine({ count: t.statements?.length ?? 0 })}</span>
                    {/if}
                  </td>
                  <td data-label={m.colKind()}>
                    {t.kind === "sql"
                      ? m.kindSql()
                      : t.kind === "python"
                        ? m.kindPython()
                        : t.kind === "condition"
                          ? m.kindCondition()
                          : t.kind === "run_job"
                            ? m.kindRunJob()
                            : t.kind}
                  </td>
                  <td data-label={m.colAfter()}>
                    {t.after?.length
                      ? t.after.map((up) => (t.when?.[up] === undefined ? up : `${up} = ${t.when[up]}`)).join(", ")
                      : m.noValue()}
                  </td>
                  <td data-label={m.colRetries()}>{t.retries ?? 0}</td>
                  <td data-label={m.colTimeout()}>
                    {t.timeout_seconds ? durationText(t.timeout_seconds * 1000, loc) : m.noValue()}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else if tab === "triggers"}
        {#if j.paused}<p class="k-callout k-callout--warn">{m.pausedNote()}</p>{/if}
        {#if (j.definition.triggers ?? []).length === 0}
          <p class="jb-quiet">{m.noTriggers()}</p>
        {:else}
          <ul class="jb-triggers">
            {#each j.definition.triggers ?? [] as t, i (i)}<li>{triggerText(t)}</li>{/each}
          </ul>
        {/if}
      {:else if tab === "versions"}
        {#if versions.isPending}
          <Loading lines={3} />
        {:else if versions.isError}
          <ErrorState read error={versions.error} onRetry={() => versions.refetch()} />
        {:else if versions.data}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.versionsLabel()}>
            <table class="k-grid k-grid--cards">
              <thead>
                <tr><th>{m.colVersion()}</th><th>{m.colCreated()}</th><th>{m.colBy()}</th></tr>
              </thead>
              <tbody>
                {#each versions.data.pages.flatMap((p) => p.items) as v (v.number)}
                  <tr>
                    <td class="lead" data-label={m.colVersion()}>
                      {v.number}
                      {#if v.number === j.current_version}<span class="k-badge">{m.current()}</span>{/if}
                    </td>
                    <td data-label={m.colCreated()}>{time(v.created_at)}</td>
                    <td data-label={m.colBy()}>{principalText(v.created_by)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
            {#if versions.hasNextPage}
              <div class="k-grid-foot">
                <button
                  class="k-btn k-btn--sm"
                  disabled={versions.isFetchingNextPage}
                  onclick={() => versions.fetchNextPage()}
                >
                  {m.showMore()}
                </button>
              </div>
            {/if}
          </div>
        {/if}
      {:else}
        <div class="jb-code-actions">
          <button class="k-btn k-btn--sm" onclick={() => copy(definitionText(j))}>
            {copied ? m.copied() : m.copy()}
          </button>
          <button class="k-btn k-btn--sm" onclick={() => download(j)}>{m.download()}</button>
        </div>
        <pre class="jb-code" aria-label={m.codeLabel()}>{definitionText(j)}</pre>
      {/if}
    </div>
  {/if}
</div>
