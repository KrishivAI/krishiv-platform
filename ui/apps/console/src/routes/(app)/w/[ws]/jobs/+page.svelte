<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Jobs, `/w/{ws}/jobs` (the server's `GET …/jobs`): the jobs the person may read, a row each: how its last run went, its
     last 10 runs as bars, and its next run (from `GET …/jobs/fires`). "Only mine" is `mine=1` in the address. A link
     may ask for `failing=1` or `compute=`; such a filter shows while it is set, so that it can be taken off. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { navigating, page } from "$app/state";
  import { untrack } from "svelte";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as ml from "#lib/i18n/gen/jobs-list.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    firstFires,
    jobFilterSearch,
    nextRun,
    parseJobFilters,
    recentRuns,
    type Job,
    type JobFilters,
  } from "#lib/jobs/model.ts";
  import { whileMoving } from "#lib/jobs/moving.ts";
  import { jobFiresQuery, jobsQuery } from "#lib/jobs/queries.ts";
  import { jobIcon, jobLine } from "#lib/jobs/row.ts";
  import RunBars from "#lib/jobs/RunBars.svelte";
  import { shortText } from "#lib/jobs/when.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const filters = $derived(parseJobFilters(page.url.searchParams));
  const list = createInfiniteQuery(() => ({
    ...jobsQuery(ws, filters),
    refetchInterval: whileMoving,
    // The rows stay while others of the same workspace are read.
    placeholderData: (before, query) => (query?.queryKey[1] === ws ? before : undefined),
  }));
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const fires = createQuery(() => jobFiresQuery(ws));
  const soonest = $derived(firstFires(fires.data?.fires ?? []));
  const nextOf = (job: Job) => nextRun(job, soonest.get(job.id), fires.data?.complete ?? false);
  // The list is read again on its own, and the fires read before know nothing of a job that is new or changed in it.
  const versions: Record<string, number | undefined> = {};
  $effect(() => {
    if (!fires.data || fires.isFetching || list.isPlaceholderData) return;
    const older = fires.dataUpdatedAt < list.dataUpdatedAt;
    let again = false;
    for (const job of shown) {
      const was = versions[job.id];
      again ||= older && was !== job.version && (was !== undefined || nextOf(job).kind === "far");
      versions[job.id] = job.version;
    }
    if (again) void untrack(() => fires.refetch());
  });
  // Only with the right, and only in a release whose engine runs a job.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("job") ?? false);
  // `?new=` opens a window over the list ("New" here and in the frame).
  const newJobWindow = () => import("#lib/jobs/NewJob.svelte");
  const asks = $derived(page.url.searchParams.get("new"));
  const view = $derived(canCreate && (asks === "job" || asks === "query") ? asks : undefined);
  /** With the search as it stands in the field: what was typed a moment ago is not in the address yet. */
  function newAddress(next: string | null | undefined, of: JobFilters = { ...filters, q: search.trim() }) {
    const search = jobFilterSearch(of);
    const asked = !next ? search : `${search}${search ? "&" : "?"}new=${next}`;
    return resolve("/(app)/w/[ws]/jobs", { ws }) + asked;
  }
  function showNew(next: "job" | "query" | undefined) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved in newAddress
    void goto(newAddress(next), { replace: true, reset: false });
  }
  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  /** A window opened a moment ago stays: a search typed just before it is asked for while it is open. */
  function show(next: JobFilters) {
    // That window's address may still be on its way.
    const to = navigating.to?.url ?? page.url;
    const address = newAddress(to.searchParams.get("new"), next);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved in newAddress
    void goto(address, { replace: true, reset: false });
  }

  // The field runs ahead of the address while someone types; any other change of the address sets the field.
  let search = $state(untrack(() => filters.q));
  let asked = untrack(() => filters.q);
  const q = $derived(filters.q);
  const computeFilter = () => import("#lib/jobs/ComputeFilter.svelte");
  $effect(() => {
    if (q !== asked) search = asked = q;
  });
  $effect(() => {
    const text = search.trim();
    if (text === asked) return;
    const timer = setTimeout(() => {
      asked = text;
      show({ ...untrack(() => filters), q: text });
    }, 250);
    return () => clearTimeout(timer);
  });

  function clear() {
    // The field too: text typed a moment ago is not in the address yet, and would be asked for after this.
    search = asked = "";
    show({ q: "", failing: false, compute: "", mine: false });
  }

  function nextText(job: Job): string {
    const next = nextOf(job);
    if (next.kind === "at") return m.nextAt({ time: shortText(next.at, now, loc) });
    // While they are read again the fires may not be this job's yet.
    if (next.kind === "none" || fires.isFetching) return "";
    // The fires could not be read, or their list stops before this job's first one.
    return next.kind === "far" && !fires.isError ? m.nextFar() : ml.nextUnknown();
  }
</script>

{#snippet more()}
  {#if list.hasNextPage}
    <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={() => list.fetchNextPage()}>
      {m.showMore()}
    </button>
  {/if}
{/snippet}

{#snippet newJob(look: string)}
  {#if canCreate}
    <!-- eslint-disable svelte/no-navigation-without-resolve -- resolved in newAddress -->
    <a class={look} href={newAddress("job")} data-sveltekit-replacestate data-sveltekit-noscroll>
      <Icon name="plus" />{m.newJob()}
    </a>
    <!-- eslint-enable svelte/no-navigation-without-resolve -->
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} help={m.emptyBody()} bar={canCreate}>
    {#snippet actions()}
      <MoreMenu name={m.title()}>
        {#snippet items(close)}
          {#if caps.data?.menu.includes("pipelines")}
            <a role="menuitem" href={resolve("/(app)/w/[ws]/pipelines", { ws })} onclick={close}>
              {frame.menuPipelines()}
            </a>
          {/if}
          <a role="menuitem" href={resolve("/(app)/w/[ws]/jobs/schedule", { ws })} onclick={close}>
            {m.scheduleLink()}
          </a>
          <a role="menuitem" href={resolve("/(app)/w/[ws]/projects", { ws })} onclick={close}>{m.projects()}</a>
        {/snippet}
      </MoreMenu>
      {@render newJob("k-btn k-btn--primary")}
    {/snippet}
  </PageHead>

  <FilterRow
    label={m.filtersLabel()}
    bind:search
    searchLabel={m.searchLabel()}
    set={[filters.mine, filters.failing, filters.compute].filter(Boolean).length}
    phone="set"
  >
    <label class="k-filter">
      <input
        type="checkbox"
        checked={filters.mine}
        onchange={(e) => show({ ...filters, q: search.trim(), mine: e.currentTarget.checked })}
      />
      <span>{m.filterMine()}</span>
    </label>
    {#if filters.failing}
      <label class="k-filter">
        <input type="checkbox" checked onchange={() => show({ ...filters, q: search.trim(), failing: false })} />
        <span>{m.filterFailing()}</span>
      </label>
    {/if}
    {#if filters.compute}
      <Lazy load={computeFilter}>
        {#snippet children(ComputeFilter)}
          <ComputeFilter
            {ws}
            value={filters.compute}
            onchange={(compute) => show({ ...filters, q: search.trim(), compute })}
          />
        {/snippet}
      </Lazy>
    {/if}
  </FilterRow>

  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if shown.length === 0}
    {#if filters.failing || filters.compute || filters.mine || filters.q}
      <Empty
        title={filters.q || filters.compute || filters.mine ? m.noFoundTitle() : m.noMatchTitle()}
        body={filters.mine
          ? m.noFoundMineBody()
          : filters.compute
            ? m.noFoundComputeBody()
            : !filters.q
              ? m.noMatchBody()
              : filters.failing
                ? m.noFoundFailingBody({ text: filters.q })
                : m.noFoundBody({ text: filters.q })}
        icon="search"
      >
        {#snippet actions()}
          <button class="k-btn" onclick={clear}>{m.clearFilters()}</button>
          {@render more()}
        {/snippet}
      </Empty>
    {:else}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="jobs">
        {#snippet actions()}{@render newJob("k-btn")}{/snippet}
      </Empty>
    {/if}
  {:else}
    <ul class="k-list jb-list" aria-label={m.listLabel()}>
      {#each shown as job (job.id)}
        <ListRow
          {...jobIcon(job)}
          name={job.name}
          href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id })}
          line={jobLine(job, now, loc)}
          end={nextText(job)}
        >
          <RunBars runs={recentRuns(job)} {now} locale={loc} />
        </ListRow>
      {/each}
    </ul>
    {#if list.hasNextPage}<div class="jb-more">{@render more()}</div>{/if}
  {/if}
</div>

{#if view}
  <Lazy load={newJobWindow}>
    {#snippet children(NewJob)}
      <NewJob {ws} {view} pipelines={caps.data?.create.includes("pipeline") ?? false} onview={showNew} />
    {/snippet}
  </Lazy>
{/if}
