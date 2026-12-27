<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog's first page, `/w/{ws}/catalog`: the catalogs and registered databases the person may USE (hidden
     means absent), each a link to its page, then the connections. The search field and the tree are the layout's; a
     phone has the field here and goes down through this list. Branches are linked only once the server serves them. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { branchesQuery } from "#lib/catalog/branches.ts";
  import { catalogsQuery } from "#lib/catalog/queries.ts";
  import { addressOf, kindName } from "#lib/catalog/connectors.ts";
  import { connectionsQuery } from "#lib/catalog/external.ts";
  import { FOREIGN_CATALOGS_SERVED } from "#lib/catalog/served.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as n from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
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
  const pathOf = (parts: string[]) => parts.map(encodeURIComponent).join("/");

  const caps = createQuery(() => capabilitiesQuery(ws));
  const canConnect = $derived(caps.data?.create.includes("connection") ?? false);
  const phone = new MediaQuery("(max-width: 767px)");
  const search = () => import("#lib/catalog/NameSearch.svelte");
  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
</script>

<svelte:head><title>{m.explorerTitle()} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>
<div class="k-page k-page--wide">
  <PageHead title={m.explorerTitle()} lead={m.explorerIntro()} tabsLabel={m.explorerPages()}>
    {#snippet actions()}
      {#if canConnect}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>
          {FOREIGN_CATALOGS_SERVED ? x.connectTitle() : x.connectNew()}
        </a>
      {/if}
    {/snippet}
    {#snippet tabs()}
      {#if branchesServed}
        <a class="k-tab" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__branches" })}>
          {m.tabBranches()}
        </a>
      {/if}
      <a class="k-tab" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" })}>
        {m.deletedTitle()}
      </a>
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
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--rows" aria-label={m.explorerCatalogs()}>
        <thead>
          <tr>
            <th scope="col">{m.listName()}</th>
            <th scope="col">{m.listType()}</th>
            <th scope="col">{m.listComment()}</th>
            <th scope="col">{m.listCreated()}</th>
          </tr>
        </thead>
        <tbody>
          {#each items as c (c.id)}
            <tr>
              <td class="lead">
                {#if c.kind === "foreign"}
                  <a href={resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: pathOf([c.name]) })}>
                    {c.name}
                  </a>
                {:else}
                  <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: pathOf([c.name]) })}>{c.name}</a>
                {/if}
              </td>
              <td>{c.kind === "foreign" ? x.external() : m.typeCatalog()}</td>
              <td>{c.comment ?? ""}</td>
              <td data-label={m.listCreated()}>{when.format(new Date(c.created_at))}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if !catalogs.hasNextPage}<p class="count">{m.listCount({ count: items.length })}</p>{/if}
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

<style>
  .find {
    margin-bottom: var(--space-4);
  }
  .count {
    color: var(--muted);
  }
</style>
