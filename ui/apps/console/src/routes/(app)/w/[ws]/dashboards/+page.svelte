<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Dashboards, `/w/{ws}/dashboards`: the dashboards the person may read, newest change first, with "Only mine" in the
     address. Finding is done here: the server has no search over dashboards. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { ago } from "#lib/ago.ts";
  import { dashboardsQuery } from "#lib/dashboards/queries.ts";
  import { isMe } from "#lib/dashboards/text.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const list = createInfiniteQuery(() => ({ ...dashboardsQuery(ws, mine), placeholderData: keepPreviousData }));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("dashboard") ?? false);
  const rows = $derived(list.data?.pages.flatMap((p) => p.items));
  const now = Date.now();
  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  const form = () => import("#lib/dashboards/NewDashboard.svelte");
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (!canCreate || page.url.searchParams.get("new") !== "dashboard") return;
    creating = asked = true;
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }), { replace: true, reset: false });
  });

  function setMine(on: boolean) {
    const search = on ? "?owner=me" : "";
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }) + search, { replace: true, reset: false });
  }

  /** Finding looks through every page of the list; without it they are read one at a time. */
  let find = $state("");
  const words = $derived(find.trim().toLowerCase());
  $effect(() => {
    if (words && list.hasNextPage && !list.isFetching && !list.isError) void list.fetchNextPage();
  });
  const shown = $derived(rows?.filter((d) => (d.title || d.name).toLowerCase().includes(words)));
  const start = () => (creating = asked = true);
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()}>
    {#snippet actions()}
      {#if canCreate && (rows?.length || mine)}
        <button class="k-btn k-btn--primary" onclick={start}><Icon name="plus" small />{m.newShort()}</button>
      {/if}
    {/snippet}
  </PageHead>
  {#if rows?.length || mine}
    <div class="db-find">
      <div class="k-input-icon">
        <Icon name="search" small />
        <input
          class="k-input"
          type="search"
          placeholder={m.find()}
          aria-label={m.find()}
          autocomplete="off"
          bind:value={find}
        />
      </div>
      <label class="k-check">
        <input type="checkbox" checked={mine} onchange={(e) => setMine(e.currentTarget.checked)} />{m.filterMine()}
      </label>
    </div>
  {/if}
  {#if shown?.length}
    <div class="db-list">
      <ul class="db-rows" aria-label={m.listLabel()} aria-busy={list.isPlaceholderData}>
        {#each shown as d (d.id)}
          <li class="db-row">
            <Icon name="dash" />
            <span class="what">
              <a class="k-row-link" href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: d.id })}>
                {d.title || d.name}
              </a>
              <span class="sub">{m.changed({ time: ago(d.updated_at, locale(), now) })}</span>
            </span>
            <span class="end">{isMe(d.created_by, me.data?.id) ? m.you() : d.created_by.name}</span>
          </li>
        {/each}
      </ul>
      {#if !words && list.hasNextPage}
        <button class="k-btn" disabled={list.isFetchingNextPage} onclick={() => void list.fetchNextPage()}>
          {m.showMore()}
        </button>
      {/if}
    </div>
  {:else if list.isPending || (words && list.hasNextPage && !list.isError)}
    <Loading lines={4} />
  {:else if rows?.length}
    <Empty title={m.noMatch()} icon="search" heading={2} />
  {:else if rows && mine}
    <Empty title={m.noneMine()} icon="dash" heading={2}>
      {#snippet actions()}<button class="k-btn" onclick={() => setMine(false)}>{m.showAll()}</button>{/snippet}
    </Empty>
  {:else if rows}
    <Empty title={m.emptyTitle()} body={canCreate ? m.emptyBody() : m.emptyBodyView()} icon="dash" heading={2}>
      {#snippet actions()}
        {#if canCreate}<button class="k-btn k-btn--primary" onclick={start}>{m.newDashboard()}</button>{/if}
      {/snippet}
    </Empty>
  {/if}
  {#if list.isError}
    <ErrorState
      read
      heading={2}
      error={list.error}
      onRetry={() => void (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch())}
    />
  {/if}
  {#if asked}
    <Lazy load={form}>
      {#snippet children(NewDashboard)}<NewDashboard {ws} bind:open={creating} />{/snippet}
    </Lazy>
  {/if}
</div>
