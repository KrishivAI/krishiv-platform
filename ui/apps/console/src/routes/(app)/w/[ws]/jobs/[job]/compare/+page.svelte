<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Compare runs, `/w/{ws}/jobs/{job}/compare?a=&b=`: "it worked yesterday and failed today: why?"
     One sentence of what differs and what is the same, the two runs side by side, the tasks (only those that differ,
     unless asked), and the diff of each changed part of the definition. No route compares runs: the page reads both
     runs, their tasks and their job versions, and compares them (`compareRuns`). Both runs are in the address; without
     them the newest run is compared with the last one before it that succeeded. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import "#lib/jobs/compare.css";
  import { untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as cm from "#lib/i18n/gen/jobs-compare.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { compareRuns, sameVersion } from "#lib/jobs/compare.ts";
  import { defaultOther, pairSearch } from "#lib/jobs/pair.ts";
  import { runStateView, type Run } from "#lib/jobs/model.ts";
  import { jobQuery, jobRunsQuery, runQuery, runTasksQuery } from "#lib/jobs/queries.ts";
  import { jobVersionQuery } from "#lib/jobs/rerun.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const jobName = $derived(page.params.job ?? "");
  const a = $derived(page.url.searchParams.get("a") || undefined);
  const b = $derived(page.url.searchParams.get("b") || undefined);

  const job = createQuery(() => jobQuery(ws, jobName));
  const runs = createInfiniteQuery(() => ({
    ...jobRunsQuery(ws, job.data?.id ?? ""),
    enabled: job.data !== undefined,
  }));
  const listed = $derived(runs.data?.pages.flatMap((p) => p.items) ?? []);
  const busy = (r: Run) => runStateView(r.state).busy;
  const chosen = $derived(a !== undefined && b !== undefined && a !== b);
  const polled = (q: { state: { data?: Run } }) => (q.state.data && busy(q.state.data) ? LIVE_POLL_MS : false);
  const runOf = (id: () => string | undefined) =>
    createQuery(() => ({ ...runQuery(ws, id() ?? ""), enabled: chosen, refetchInterval: polled }));
  const runA = runOf(() => a);
  const runB = runOf(() => b);
  const tasksOf = (id: () => string | undefined, run: () => Run | undefined) =>
    createQuery(() => {
      const r = run();
      return {
        ...runTasksQuery(ws, id() ?? ""),
        enabled: chosen && r !== undefined,
        refetchInterval: r && busy(r) ? LIVE_POLL_MS : (false as const),
      };
    });
  const tasksA = tasksOf(
    () => a,
    () => runA.data,
  );
  const tasksB = tasksOf(
    () => b,
    () => runB.data,
  );
  // A run and its tasks are read apart: once the run is read as ended its tasks are read once more, since the last read
  // may be from before that.
  const endOf = (r: Run | undefined) => (r && !busy(r) ? `${r.id} ${r.repair_pass}` : undefined);
  const endedA = $derived(endOf(runA.data));
  const endedB = $derived(endOf(runB.data));
  $effect(() => {
    if (endedA) untrack(() => void tasksA.refetch());
  });
  $effect(() => {
    if (endedB) untrack(() => void tasksB.refetch());
  });
  // The definitions are read only when they can differ; the job of a run may since be deleted, its versions with it.
  const apart = $derived(chosen && runA.data && runB.data ? !sameVersion(runA.data, runB.data) : false);
  const definitionOf = (run: () => Run | undefined) =>
    createQuery(() => {
      const r = run();
      return jobVersionQuery(ws, r?.job_id ?? "", r?.job_version ?? 0, apart && r?.job_version != null);
    });
  const definitionA = definitionOf(() => runA.data);
  const definitionB = definitionOf(() => runB.data);

  const reads = $derived([
    runA,
    runB,
    tasksA,
    tasksB,
    ...(apart && runA.data?.job_version != null ? [definitionA] : []),
    ...(apart && runB.data?.job_version != null ? [definitionB] : []),
  ]);
  const failed = $derived(reads.find((q) => q.isError && q.data === undefined));
  const c = $derived.by(() => {
    if (!chosen || reads.some((q) => q.data === undefined)) return undefined;
    if (!runA.data || !runB.data || !tasksA.data || !tasksB.data) return undefined;
    return compareRuns(
      { run: runA.data, attempts: tasksA.data, definition: definitionA.data?.definition ?? null },
      { run: runB.data, attempts: tasksB.data, definition: definitionB.data?.definition ?? null },
    );
  });
  const retry = () => reads.filter((q) => q.isError).forEach((q) => void q.refetch());
  const name = $derived(job.data?.name ?? runA.data?.job_name ?? jobName);

  // The address always names the pair that shows, so a copied link keeps meaning the same two runs.
  function show(nextA: string | undefined, nextB: string | undefined) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/jobs/[job]/compare", { ws, job: jobName }) + pairSearch(nextA, nextB), {
      replace: true,
      reset: false,
    });
  }
  $effect(() => {
    if (a || listed.length === 0) return;
    const right = b ?? listed[0]?.id;
    const left = right ? defaultOther(listed, right) : undefined;
    if (left) untrack(() => show(left, right));
  });

  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  const time = (iso: string) => nameText(iso, now, loc);
  // A chosen run that the list has not reached is still an option of its select.
  const known = (id: string) => listed.find((r) => r.id === id) ?? [runA.data, runB.data].find((r) => r?.id === id);
  const options = $derived.by(() => {
    const ids = listed.map((r) => r.id);
    return [...ids, ...[...new Set([a, b])].filter((id) => id !== undefined && !ids.includes(id))] as string[];
  });
  const optionText = (id: string) => {
    const r = known(id);
    return r ? cm.option({ run: id, state: runStateView(r.state).word, time: time(r.queued_at) }) : id;
  };

  // The comparison and its texts load apart from the pickers.
  const comparison = () => import("#lib/jobs/Comparison.svelte");
  const missing = (e: unknown) => e instanceof ApiError && e.status === 404;
</script>

{#snippet picker(label: string, id: string, value: string | undefined, pick: (run: string) => void)}
  <div class="k-field">
    <label for={id}>{label}</label>
    <span class="k-select-wrap">
      <select {id} class="k-select" value={value ?? ""} onchange={(e) => pick(e.currentTarget.value)}>
        {#if !value}<option value="" disabled>{cm.choose()}</option>{/if}
        {#each options as run (run)}<option value={run}>{optionText(run)}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
{/snippet}

{#snippet help()}
  <p>{cm.sameRule()}</p>
  <p>{cm.pythonNote()}</p>
  <p>{cm.notCompared()}</p>
{/snippet}
{#snippet actions()}
  <button class="k-btn" onclick={() => show(b, a)}>{cm.swap()}</button>
  <MoreMenu name={cm.title()}>
    {#snippet items(close)}
      {#each [["A", a], ["B", b]] as const as [side, run] (side)}
        {#if run}
          <a
            role="menuitem"
            href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: jobName, run })}
            onclick={close}
          >
            {cm.open({ name: side })}
          </a>
        {/if}
      {/each}
    {/snippet}
  </MoreMenu>
{/snippet}

<svelte:head><title>{cm.title()} · {name} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={cm.title()}
    crumbs={[
      { href: resolve("/(app)/w/[ws]/jobs", { ws }), label: m.crumb() },
      { href: resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobName }), label: name },
    ]}
    {help}
    actions={a && b ? actions : undefined}
  />

  {#if job.isPending || (job.data && runs.isPending)}
    <Loading lines={6} />
  {:else if missing(job.error) && !(a && b)}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if job.isError && !missing(job.error)}
    <ErrorState read error={job.error} onRetry={() => job.refetch()} />
  {:else if runs.isError}
    <ErrorState read error={runs.error} onRetry={() => runs.refetch()} />
  {:else if options.length < 2 && !runs.hasNextPage && !(a && b)}
    <Empty title={cm.oneRunTitle()} body={cm.oneRunBody()} icon="jobs" />
  {:else}
    <div class="jc-pick">
      {@render picker(cm.runA(), "jc-a", a, (run) => show(run, b))}
      {@render picker(cm.runB(), "jc-b", b, (run) => show(a, run))}
    </div>
    {#if runs.hasNextPage}
      <p>
        <button class="k-btn k-btn--sm" disabled={runs.isFetchingNextPage} onclick={() => runs.fetchNextPage()}>
          {cm.olderRuns()}
        </button>
      </p>
    {/if}
    {#if !a || !b}
      <Empty title={cm.pickTitle()} body={cm.pickBody()} icon="jobs" />
    {:else if a === b}
      <p class="k-callout k-callout--warn">{cm.sameRun()}</p>
    {:else if missing(failed?.error)}
      <Empty title={cm.notFoundTitle()} body={cm.notFoundBody()} icon="search" />
    {:else if failed}
      <ErrorState read error={failed.error} onRetry={retry} />
    {:else if !c}
      <Loading lines={6} />
    {:else}
      {#await comparison()}
        <Loading lines={6} />
      {:then { default: Comparison }}
        <Comparison {c} {now} />
      {:catch error}
        <ErrorState read {error} />
      {/await}
    {/if}
  {/if}
</div>
