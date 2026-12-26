<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A dashboard, `/w/{ws}/dashboards/{dashboard}`: its panels in their grid, read with the viewer's rights on their
     compute, for the time range and the variables in the address. View only: the editor is a page of its own. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { choiceSearch, readChoices, runBody, type Choices } from "#lib/dashboards/choices.ts";
  import { hasRows, phoneOrder, readDashboard } from "#lib/dashboards/document.ts";
  import Filters from "#lib/dashboards/Filters.svelte";
  import { dashboardQuery, dashboardsKey, runQuery } from "#lib/dashboards/queries.ts";
  import { isMe, noCompute, refreshText } from "#lib/dashboards/text.ts";
  import Tile from "#lib/dashboards/Tile.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { meQuery } from "#lib/session.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.dashboard ?? "");
  const object = createQuery(() => dashboardQuery(ws, id));
  const me = createQuery(() => meQuery());
  const d = $derived(object.data ? readDashboard(object.data.document) : undefined);
  const choices = $derived<Choices>(d ? readChoices(page.url.searchParams, d) : { range: null, variables: {} });
  const run = createQuery(() => ({
    ...runQuery(ws, id, {
      version: object.data?.version,
      refresh: d?.refresh ?? "off",
      enabled: d !== undefined && d.panels.some(hasRows),
      request: runBody(choices),
    }),
    // The panels keep their last rows while the next choice is read; another dashboard starts empty.
    placeholderData: (before, query) => (query?.queryKey[3] === id ? before : undefined),
  }));
  const parts = $derived(new Map(run.data?.panels.map((p) => [p.panel, p])));
  const phone = new MediaQuery("(max-width: 767px)");
  const panels = $derived(d ? (phone.current ? phoneOrder(d.panels) : d.panels) : []);
  const title = $derived(d?.title || object.data?.name || m.untitled());
  const refused = $derived(noCompute(run.error));
  const offer = $derived(object.data ? undefined : offerOf(object.error));
  const missing = $derived(object.error instanceof ApiError && object.error.status === 404);
  const every = $derived(d ? refreshText(d.refresh) : null);
  let now = $state(Date.now());

  const client = useQueryClient();
  const history = $derived(page.url.searchParams.has("history"));
  /** The version whose row is open in the panel. */
  const opened = $derived(Number(page.url.searchParams.get("version")) || undefined);
  let historyButton = $state<HTMLButtonElement>();
  const historyPanel = () => import("#lib/dashboards/History.svelte");
  /** The dashboard was restored, or somebody else saved it: the panels run again when its version is another. */
  async function saved() {
    await object.refetch();
    void client.invalidateQueries({ queryKey: [...dashboardsKey(ws), "list"] });
  }
  function closeHistory() {
    open(choices, false);
    historyButton?.focus();
  }
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  /** The address holds what the page shows: the choices, whether the History panel is open, and at which version. */
  function open(c: Choices, withHistory: boolean, number?: number) {
    if (!d) return;
    let search = choiceSearch(c, d);
    if (withHistory) search += `${search ? "&" : "?"}history=1${number ? `&version=${number}` : ""}`;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: id }) + search, {
      replace: true,
      reset: false,
    });
  }

  const shareActions = () => import("#lib/share/ShareActions.svelte");
</script>

{#snippet toList()}<a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards", { ws })}>{m.backToList()}</a>{/snippet}

<svelte:head><title>{d ? title : m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page k-page--full db-page">
  {#if object.isPending}
    <Loading lines={5} />
  {:else if offer}
    <Refused {ws} {offer} />
  {:else if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="dash" heading={1} actions={toList} />
  {:else if !object.data || !d}
    <h1 class="sr-only">{m.title()}</h1>
    <ErrorState error={object.error} onRetry={() => object.refetch()} />
  {:else}
    <div class="k-page-head">
      <div>
        <h1>{title}</h1>
        <p class="sub">
          {d.compute ? m.runsOn({ compute: d.compute }) : m.runsOnDefault()}
          {isMe(object.data.created_by, me.data?.id)
            ? m.ownedByYou()
            : m.ownedBy({ owner: object.data.created_by.name })}
          {#if run.data && !run.isPlaceholderData}
            {m.updatedAt({ time: startedText(new Date(run.dataUpdatedAt).toISOString(), now, locale()) })}
          {/if}
          {#if every}{every}.{/if}
        </p>
      </div>
      <div class="actions">
        <Lazy load={shareActions}>
          {#snippet children(ShareActions)}
            <ShareActions {ws} object={`dashboard/${id}`} name={d.title} />
          {/snippet}
        </Lazy>
        {#if d.panels.some(hasRows)}
          <button class="k-btn" disabled={run.isFetching} onclick={() => run.refetch()}>
            <Icon name="refresh" small />{m.refresh()}
          </button>
        {/if}
        <button
          bind:this={historyButton}
          class="k-btn"
          aria-expanded={history}
          aria-controls={history ? "db-history" : undefined}
          onclick={() => open(choices, !history)}
        >
          {m.history()}
        </button>
        <!-- A phone reads dashboards; it has no room to place panels. -->
        {#if !phone.current && may(object.data, "WRITE")}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards/[dashboard]/edit", { ws, dashboard: id })}>
            {m.edit()}
          </a>
        {/if}
      </div>
    </div>
    {#if history}
      {#key id}
        <Lazy load={historyPanel}>
          {#snippet children(History)}
            <History
              id="db-history"
              {ws}
              dashboard={id}
              version={object.data?.version ?? 0}
              {opened}
              mayRestore={object.data !== undefined && may(object.data, "WRITE")}
              {d}
              onOpen={(number) => open(choices, true, number)}
              onSaved={saved}
              onClose={closeHistory}
            />
          {/snippet}
        </Lazy>
      {/key}
    {/if}
    <Filters {d} {choices} choose={(c) => open(c, history, opened)} />
    {#if d.panels.length === 0}
      <Empty title={m.noPanelsTitle()} body={m.noPanelsBody()} icon="dash" />
    {:else if refused}
      <Empty title={m.noComputeTitle()} body={m.noComputeBody()} icon="lock" actions={toList} />
    {:else}
      {#if run.isError}<ErrorState error={run.error} onRetry={() => run.refetch()} />{/if}
      {#if !run.isError || run.data}
        <div class="db-grid">
          {#each panels as p (`${id}/${p.id}`)}
            <Tile
              {ws}
              panel={p}
              run={parts.get(p.id)}
              renewing={run.isFetching && run.data !== undefined}
              {now}
              retry={() => run.refetch()}
            />
          {/each}
        </div>
      {/if}
    {/if}
  {/if}
</div>
