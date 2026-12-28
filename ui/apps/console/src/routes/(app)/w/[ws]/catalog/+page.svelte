<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog's first page, `/w/{ws}/catalog`: the catalogs and registered databases the person may USE (hidden
     means absent), each a link to its page, then the connections. The filters are in the address. The search field and
     the tree are the layout's; a phone has the field here and goes down through this list. Branches, what was deleted
     and a new connection are in the "…" menu, branches only once the server serves them. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { branchesQuery } from "#lib/catalog/branches.ts";
  import CatalogRow from "#lib/catalog/CatalogRow.svelte";
  import { isOwner } from "#lib/catalog/owner.ts";
  import { catalogsQuery } from "#lib/catalog/queries.ts";
  import { addressOf, kindName } from "#lib/catalog/connectors.ts";
  import { connectionsQuery } from "#lib/catalog/external.ts";
  import { FOREIGN_CATALOGS_SERVED, TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const catalogs = createInfiniteQuery(() => catalogsQuery(ws));
  const items = $derived(catalogs.data?.pages.flatMap((p) => p.items) ?? []);
  // Connections join the page when the caller may use any; a server without them yet answers 404 and the page is whole.
  const connections = createInfiniteQuery(() => ({ ...connectionsQuery(ws), retry: false }));
  const linked = $derived(connections.data?.pages.flatMap((p) => p.items) ?? []);
  // A server without the connections routes answers 404: then there is no list, and nothing to say.
  const connectionsFailed = $derived(
    connections.isError &&
      !connections.isFetchNextPageError &&
      !(connections.error instanceof ApiError && connections.error.status === 404),
  );
  // Branches are linked once the server answers its list: one without the branch routes yet answers 404, and a
  // link would lead to an error page. The same entry is the one the Branches page reads first.
  const branches = createInfiniteQuery(() => ({ ...branchesQuery(ws), retry: false }));
  const branchesServed = $derived(
    branches.isSuccess || (branches.isError && !(branches.error instanceof ApiError && branches.error.status === 404)),
  );

  const me = createQuery(() => meQuery());
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const kind = $derived.by(() => {
    const asked = page.url.searchParams.get("type");
    return asked === "managed" || asked === "foreign" ? asked : "";
  });
  const set = $derived((mine ? 1 : 0) + (kind ? 1 : 0));
  const shown = $derived(
    items.filter(
      (c) => (!mine || isOwner(c.owner, me.data?.id)) && (!kind || (c.kind === "foreign") === (kind === "foreign")),
    ),
  );
  // The server's list takes no filter, so a filter needs all of it: what matches may be on a later page.
  const reading = $derived(set > 0 && catalogs.hasNextPage && !catalogs.isFetchNextPageError);
  $effect(() => {
    if (reading && !catalogs.isFetching) void catalogs.fetchNextPage();
  });
  function filter(next: { mine?: boolean; kind?: string }) {
    const to = { mine, kind, ...next };
    const parts = [...(to.mine ? ["owner=me"] : []), ...(to.kind ? [`type=${to.kind}`] : [])];
    const search = parts.length > 0 ? `?${parts.join("&")}` : "";
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/catalog", { ws }) + search, { replace: true, reset: false });
  }

  const caps = createQuery(() => capabilitiesQuery(ws));
  const canConnect = $derived(caps.data?.create.includes("connection") ?? false);
  const canLoad = $derived(TABLE_LOADS_SERVED && (caps.data?.create.includes("table") ?? false));
  const canCreate = $derived(caps.data?.create.includes("catalog") ?? false);
  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (!canCreate || page.url.searchParams.get("new") !== "catalog") return;
    creating = asked = true;
    void goto(resolve("/(app)/w/[ws]/catalog", { ws }), { replace: true, reset: false });
  });
  const phone = new MediaQuery("(max-width: 767px)");
  const search = () => import("#lib/catalog/NameSearch.svelte");
  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
</script>

<svelte:head><title>{m.explorerTitle()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page k-page--wide">
  <PageHead title={m.explorerTitle()}>
    {#snippet actions()}
      {#if canLoad}
        <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__new-table" })}>
          {m.newTableTitle()}
        </a>
      {/if}
      {#if canCreate}
        <button class="k-btn" type="button" onclick={() => (creating = asked = true)}>{m.newCatalog()}</button>
      {/if}
      <MoreMenu name={m.explorerTitle()}>
        {#snippet items()}
          {#if canConnect}
            <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>
              {FOREIGN_CATALOGS_SERVED ? x.connectTitle() : x.connectNew()}
            </a>
          {/if}
          {#if branchesServed}
            <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__branches" })}>
              {m.tabBranches()}
            </a>
          {/if}
          <a role="menuitem" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" })}>
            {m.deletedTitle()}
          </a>
        {/snippet}
      </MoreMenu>
    {/snippet}
  </PageHead>

  {#if phone.current}
    <div class="find">
      <Lazy load={search}>{#snippet children(NameSearch)}<NameSearch {ws} />{/snippet}</Lazy>
    </div>
  {/if}

  {#if catalogs.isPending}
    <Loading />
  {:else if catalogs.isError && !catalogs.isFetchNextPageError}
    <ErrorState read error={catalogs.error} onRetry={() => catalogs.refetch()} />
  {:else if items.length === 0 && !catalogs.hasNextPage}
    <Empty title={m.explorerNone()} body={m.folderEmptyBody()} icon="db" />
  {:else}
    <div class="bar">
      <FilterRow label={m.filterCatalogs()} {set}>
        <label class="k-filter">
          <input type="checkbox" checked={mine} onchange={(e) => filter({ mine: e.currentTarget.checked })} />
          <span>{m.filterMine()}</span>
        </label>
        <label class="k-filter">
          <span>{m.listType()}</span>
          <select class="k-select" value={kind} onchange={(e) => filter({ kind: e.currentTarget.value })}>
            <option value="">{m.filterAny()}</option>
            <option value="managed">{m.typeCatalog()}</option>
            <option value="foreign">{x.external()}</option>
          </select>
        </label>
      </FilterRow>
      {#if !catalogs.hasNextPage}<p class="count" role="status">{m.listCount({ count: shown.length })}</p>{/if}
    </div>
    {#if shown.length > 0}
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--cards" aria-label={m.explorerCatalogs()}>
          <thead>
            <tr>
              <th scope="col">{m.listName()}</th>
              <th scope="col">{m.listType()}</th>
              <th scope="col">{m.listOwner()}</th>
              <th scope="col" class="num">{m.listSchemas()}</th>
              <th scope="col">{m.listCreated()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as c (c.id)}<CatalogRow {ws} catalog={c} me={me.data?.id} />{/each}
          </tbody>
        </table>
      </div>
    {:else if reading || (mine && me.isPending)}
      <Loading />
    {:else if !catalogs.hasNextPage}
      <Empty title={m.filterNone()} icon="db">
        {#snippet actions()}
          <button class="k-btn" type="button" onclick={() => filter({ mine: false, kind: "" })}>
            {m.filterClear()}
          </button>
        {/snippet}
      </Empty>
    {/if}
    <More list={catalogs} label={m.folderMore()} />
  {/if}

  {#if linked.length > 0}
    <h2>{x.connections()}</h2>
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--rows" aria-label={x.connections()}>
        <thead>
          <tr>
            <th scope="col">{m.listName()}</th>
            <th scope="col">{n.columnKind()}</th>
            <th scope="col">{n.columnAddress()}</th>
            <th scope="col">{x.fieldDatabase()}</th>
            <th scope="col">{m.listCreated()}</th>
          </tr>
        </thead>
        <tbody>
          {#each linked as c (c.id)}
            <tr>
              <td class="lead">
                <a href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: c.id })}>
                  {c.name}
                </a>
              </td>
              <td data-label={n.columnKind()}>{kindName(c.kind)}</td>
              <td data-label={n.columnAddress()}>{addressOf(c)}</td>
              <td data-label={x.fieldDatabase()}>{c.options.database ?? "–"}</td>
              <td data-label={m.listCreated()}>{when.format(new Date(c.created_at))}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More list={connections} label={m.folderMore()} />
  {:else if connectionsFailed}
    <h2>{x.connections()}</h2>
    <ErrorState error={connections.error} onRetry={() => connections.refetch()} />
  {/if}
</div>

{#if asked}
  {#await import("#lib/catalog/NewCatalog.svelte") then { default: NewCatalog }}
    <NewCatalog {ws} bind:open={creating} />
  {:catch error}
    <ErrorState {error} onRetry={() => location.reload()} />
  {/await}
{/if}

<style>
  .find {
    margin-bottom: var(--space-4);
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-4);
    margin-bottom: var(--space-3);
  }
  .bar :global(.k-filters) {
    margin-bottom: 0;
  }
  .count {
    margin: 0;
    color: var(--muted);
  }
</style>
