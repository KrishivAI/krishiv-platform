<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Computes, `/w/{ws}/computes` (wireframe computes.html): the
     computes the person may USE (hidden means absent), with state, size, price an hour (cloud), load, idle stop,
     engine and this month (cloud); Start with RUN, Stop with MANAGE (a confirm says running queries finish
     first); New with CREATE COMPUTE. `compute.state` on the workspace stream refreshes it. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { afterNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { untrack } from "svelte";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import {
    badgeClass,
    idleCell,
    listFilters,
    listSearch,
    price,
    refusalText,
    rowAction,
    sizeLine,
    STATES,
    stateView,
    type Compute,
  } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { onlyCompute } from "#lib/computes/only.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const list = createQuery(() => computesQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const client = useQueryClient();
  const canCreate = $derived(caps.data?.create.includes("compute") ?? false);

  $effect(() => getLive()?.watch(["compute.state"]));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(timer);
  });

  // The filters are in the address, so a filtered list can be linked and is still there on the way back.
  const asked = listFilters(page.url.searchParams);
  let name = $state(asked.name);
  let stateFilter = $state(asked.state);
  let kindFilter = $state(asked.kind);
  // A link to this page with other filters (the navigation's own has none) opens the page again without remounting it.
  afterNavigate(({ to, shallow }) => {
    if (shallow || !to) return;
    const next = listFilters(to.url.searchParams);
    name = next.name;
    stateFilter = next.state;
    kindFilter = next.kind;
  });
  $effect(() => {
    const search = listSearch({ name, state: stateFilter, kind: kindFilter });
    untrack(() => {
      if (search === shownUrl().search) return;
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
      void goto(`${page.url.pathname}${search}`, { replace: true, shallow: true });
    });
  });
  const items = $derived(list.data?.items ?? []);
  const kinds = $derived([...new Set(items.map((c) => c.kind))].sort());
  const shown = $derived(
    items.filter(
      (c) =>
        c.name.includes(name.trim().toLowerCase()) &&
        (stateFilter === "" || c.state === stateFilter) &&
        (kindFilter === "" || c.kind === kindFilter),
    ),
  );
  const filtered = $derived(name.trim() !== "" || stateFilter !== "" || kindFilter !== "");
  const sizeOf = (c: Compute) => sizes.data?.items.find((s) => s.name === c.size);
  const cloud = $derived(sizes.data?.items.some((s) => s.credits_per_hour != null) ?? false);
  const monthly = $derived(items.some((c) => c.month_credits != null));
  const fmt = $derived(new Intl.NumberFormat(locale(), { maximumFractionDigits: 1 }));

  function kindWord(kind: string): string {
    if (kind === "shared") return m.kindShared();
    if (kind === "job") return m.kindJob();
    if (kind === "pipeline") return m.kindPipeline();
    return kind;
  }

  // Start acts at once (it costs only while it runs); Stop asks first.
  let stopping = $state<Compute | undefined>();
  let stopOpen = $state(false);
  let failed = $state<{ name: string; verb: "start" | "stop"; error: unknown } | undefined>();
  const lifecycle = createMutation(() => ({
    mutationFn: async ({ c, verb }: { c: Compute; verb: "start" | "stop" }) => {
      const params = { params: { path: { ws, compute: c.name } } };
      if (verb === "start") await api.POST("/api/v1/w/{ws}/computes/{compute}:start", params);
      else await api.POST("/api/v1/w/{ws}/computes/{compute}:stop", params);
    },
    onMutate: () => (failed = undefined),
    onSuccess: () => {
      stopOpen = false;
    },
    onError: (error: unknown, { c, verb }: { c: Compute; verb: "start" | "stop" }) => {
      stopOpen = false;
      failed = { name: c.name, verb, error };
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.computeAll(ws) }),
  }));

  function act(c: Compute, verb: "start" | "stop") {
    if (verb === "start") lifecycle.mutate({ c, verb });
    else {
      stopping = c;
      stopOpen = true;
    }
  }
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={m.title()}
    {...canCreate && onlyCompute(items) ? { lead: m.secondCompute() } : {}}
    help={m.listHelp()}
  >
    {#snippet actions()}
      {#if canCreate && items.length > 0}
        <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/computes/new", { ws })}>
          <Icon name="plus" />{m.newCompute()}
        </a>
      {/if}
    {/snippet}
  </PageHead>

  {#if failed}
    <ErrorState
      error={failed.error}
      title={failed.verb === "start"
        ? m.startFailed({ name: failed.name, reason: reason(failed.error) })
        : m.stopFailed({ name: failed.name, reason: reason(failed.error) })}
    />
  {/if}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if items.length === 0}
    <Empty title={m.emptyTitle()} body={canCreate ? m.emptyBody() : m.emptyNoAccessBody()} icon="cpu">
      {#snippet actions()}
        {#if canCreate}
          <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/computes/new", { ws })}>{m.newCompute()}</a>
        {/if}
      {/snippet}
    </Empty>
  {:else}
    <FilterRow
      label={m.filtersLabel()}
      bind:search={name}
      searchLabel={m.filterNameLabel()}
      placeholder={m.filterName()}
      set={(stateFilter ? 1 : 0) + (kindFilter ? 1 : 0)}
    >
      <label class="k-filter">
        <span>{m.filterState()}</span>
        <span class="k-select-wrap">
          <select class="k-select" bind:value={stateFilter}>
            <option value="">{m.anyState()}</option>
            {#each STATES as s (s)}<option value={s}>{stateView(s).word}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </label>
      {#if kinds.length > 1 || kindFilter}
        <label class="k-filter">
          <span>{m.filterKind()}</span>
          <span class="k-select-wrap">
            <select class="k-select" bind:value={kindFilter}>
              <option value="">{m.anyKind()}</option>
              {#each kinds as k (k)}<option value={k}>{kindWord(k)}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        </label>
      {/if}
    </FilterRow>

    {#if shown.length === 0}
      <Empty title={m.noMatchTitle()} body={m.noMatchBody()} icon="search">
        {#snippet actions()}
          {#if filtered}
            <button
              class="k-btn"
              onclick={() => {
                name = "";
                stateFilter = "";
                kindFilter = "";
              }}
            >
              {m.clearFilters()}
            </button>
          {/if}
        {/snippet}
      </Empty>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--rows k-grid--btn c-list">
          <thead>
            <tr>
              <th>{m.colCompute()}</th>
              <th>{m.colState()}</th>
              <th class="c-opt2">{m.colSize()}</th>
              {#if cloud}<th class="num">{m.colPrice()}</th>{/if}
              <th class="num wide">{m.colLoad()}</th>
              <th class="wide">{m.colIdle()}</th>
              <th class="c-opt2">{m.colEngine()}</th>
              {#if monthly}<th class="num">{m.colMonth()}</th>{/if}
              <th class="acts"><span class="sr-only">{m.colActions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each shown as c (c.id)}
              {@const view = stateView(c.state)}
              {@const action = rowAction(c)}
              <tr>
                <td class="lead">
                  <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: c.name })}>{c.name}</a>
                </td>
                <td class="state">
                  <span class={badgeClass(view.tone)}>{view.word}</span>
                  {#if c.start_refusal && (c.state === "stopped" || c.state === "failed")}
                    <span class="c-refusal">{refusalText(c.start_refusal)}</span>
                  {/if}
                </td>
                <td class="c-opt2">{sizeLine(c.size, sizes.data?.items, locale())}</td>
                {#if cloud}<td class="num c-room">{price(sizeOf(c)) ?? "—"}</td>{/if}
                <td class="num wide">
                  {c.running_queries == null
                    ? "—"
                    : m.load({ running: c.running_queries, queued: c.queued_queries ?? 0 })}
                </td>
                <td class="wide">{idleCell(c, now)}</td>
                <td class="c-opt2" data-label={m.colEngine()}>{c.engine_version ?? c.engine_setting}</td>
                {#if monthly}
                  <td class="num c-room">
                    {c.month_credits == null ? "—" : m.creditsShort({ amount: fmt.format(c.month_credits) })}
                  </td>
                {/if}
                <td class="acts">
                  {#if action}
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={action === "start" ? m.startName({ name: c.name }) : m.stopName({ name: c.name })}
                      disabled={lifecycle.isPending}
                      onclick={() => act(c, action)}
                    >
                      {action === "start" ? m.start() : m.stop()}
                    </button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
</div>

{#if stopping}
  {@const c = stopping}
  <Confirm
    bind:open={stopOpen}
    title={m.stopTitle({ name: c.name })}
    action={m.stop()}
    busy={lifecycle.isPending}
    onconfirm={() => lifecycle.mutate({ c, verb: "stop" })}
  >
    {#if c.running_queries}<p>{m.stopRunning({ count: c.running_queries })}</p>{/if}
    <p>{m.stopBody()}</p>
  </Confirm>
{/if}
