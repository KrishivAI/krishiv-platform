<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspace's alerts: what state each is in, when it was last evaluated and whose it is. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/dashboards/dashboards.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { readAlert } from "#lib/alerts/document.ts";
  import NotScheduled from "#lib/alerts/NotScheduled.svelte";
  import { alertsQuery } from "#lib/alerts/queries.ts";
  import { alertView } from "#lib/alerts/state.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import * as m from "#lib/i18n/gen/alerts.ts";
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
  const list = createInfiniteQuery(() => alertsQuery(ws, mine));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("alert") ?? false);
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const now = Date.now();

  function setMine(on: boolean) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/alerts", { ws }) + (on ? "?owner=me" : ""), { replace: true });
  }
</script>

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  {#snippet create()}
    <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/alerts/new", { ws })}>
      <Icon name="plus" small />{m.newAlert()}
    </a>
  {/snippet}
  <AreaHead
    {ws}
    entry="activity"
    current="alerts"
    title={m.title()}
    lead={m.intro({ ws })}
    help={m.rules()}
    actions={canCreate ? create : undefined}
  />
  <NotScheduled />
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
      <Empty title={m.noMineTitle()} body={m.noMineBody()} icon="bell">
        {#snippet actions()}<button class="k-btn" onclick={() => setMine(false)}>{m.showAll()}</button>{/snippet}
      </Empty>
    {:else}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="bell" />
    {/if}
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr><th>{m.colTitle()}</th><th>{m.colState()}</th><th>{m.colEvaluated()}</th><th>{m.colOwner()}</th></tr>
        </thead>
        <tbody>
          {#each shown as a (a.id)}
            {@const state = alertView(a)}
            <tr>
              <td class="lead" data-label={m.colTitle()}>
                <a href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: a.id })}>
                  {readAlert(a.document).title || a.name}
                </a>
              </td>
              <td data-label={m.colState()}><span class={badgeClass(state.tone)}>{state.word}</span></td>
              <td data-label={m.colEvaluated()}>
                {a.last_evaluated_at ? startedText(a.last_evaluated_at, now, locale()) : m.never()}
              </td>
              <td data-label={m.colOwner()}>
                {a.created_by.kind === "person" && a.created_by.id === me.data?.id ? m.you() : a.created_by.name}
              </td>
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
</div>
