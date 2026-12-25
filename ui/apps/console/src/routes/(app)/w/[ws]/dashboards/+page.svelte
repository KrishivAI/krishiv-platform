<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Dashboards, `/w/{ws}/dashboards`: the dashboards the person may read, newest change first, with "Mine only" in the
     address. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { dashboardsQuery } from "#lib/dashboards/queries.ts";
  import { isMe } from "#lib/dashboards/text.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const list = createInfiniteQuery(() => dashboardsQuery(ws, mine));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("dashboard") ?? false);
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const now = Date.now();
  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (!canCreate || page.url.searchParams.get("new") !== "dashboard") return;
    creating = asked = true;
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }), { replace: true, reset: false });
  });

  function setMine(on: boolean) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }) + (on ? "?owner=me" : ""), { replace: true });
  }
</script>

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro({ ws })}</p>
    </div>
    {#if canCreate}
      <div class="actions">
        <button class="k-btn k-btn--primary" onclick={() => (creating = asked = true)}>
          <Icon name="plus" small />{m.newDashboard()}
        </button>
      </div>
    {/if}
  </div>
  <div class="q-filters" role="group" aria-label={m.filtersLabel()}>
    <label class="c-filter db-mine">
      <input type="checkbox" checked={mine} onchange={(e) => setMine(e.currentTarget.checked)} />
      {m.filterMine()}
    </label>
  </div>
  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError && !list.data}
    <ErrorState error={list.error} onRetry={() => list.refetch()} read />
  {:else if shown.length === 0}
    {#if mine}
      <Empty title={m.noMineTitle()} body={m.noMineBody()} icon="dash">
        {#snippet actions()}<button class="k-btn" onclick={() => setMine(false)}>{m.showAll()}</button>{/snippet}
      </Empty>
    {:else}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="dash" />
    {/if}
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead><tr><th>{m.colTitle()}</th><th>{m.colOwner()}</th><th>{m.colUpdated()}</th></tr></thead>
        <tbody>
          {#each shown as d (d.id)}
            <tr>
              <td class="lead" data-label={m.colTitle()}>
                <a href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: d.id })}>
                  {d.title || d.name}
                </a>
              </td>
              <td data-label={m.colOwner()}>{isMe(d.created_by, me.data?.id) ? m.you() : d.created_by.name}</td>
              <td data-label={m.colUpdated()}>{startedText(d.updated_at, now, locale())}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      <div class="k-grid-foot">
        <span>{m.shownLine({ shown: new Intl.NumberFormat(locale()).format(shown.length) })}</span>
        {#if list.hasNextPage}
          <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={() => list.fetchNextPage()}>
            {m.showMore()}
          </button>
        {/if}
      </div>
    </div>
    {#if list.isFetchNextPageError}<ErrorState error={list.error} onRetry={() => list.fetchNextPage()} />{/if}
  {/if}
  {#if asked}
    {#await import("#lib/dashboards/NewDashboard.svelte") then { default: NewDashboard }}
      <NewDashboard {ws} bind:open={creating} />
    {:catch error}
      <ErrorState {error} onRetry={() => location.reload()} />
    {/await}
  {/if}
</div>
