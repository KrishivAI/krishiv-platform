<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Catalog explorer, `/w/{ws}/catalog`: the catalogs the person may USE (hidden means absent:
     hidden means absent), each a link to its page, and "Go to" by part of a name. Recently deleted and
     Branches are linked from here; Branches only once the server serves them. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import NameSearch from "#lib/catalog/NameSearch.svelte";
  import { branchesQuery } from "#lib/catalog/branches.ts";
  import { catalogsQuery } from "#lib/catalog/queries.ts";
  import { connectionsQuery } from "#lib/catalog/external.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";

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
</script>

<svelte:head><title>{m.explorerTitle()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <h1>{m.explorerTitle()}</h1>
    {#if branchesServed}
      <a class="k-btn k-btn--ghost" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__branches" })}>
        {m.tabBranches()}
      </a>
    {/if}
    <a class="k-btn k-btn--ghost" href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" })}>
      {m.deletedTitle()}
    </a>
  </div>
  <p>{m.explorerIntro({ ws })}</p>

  <NameSearch {ws} />

  <h2>{m.explorerCatalogs()}</h2>
  {#if catalogs.isPending}
    <Loading />
  {:else if catalogs.isError && !catalogs.isFetchNextPageError}
    <ErrorState read error={catalogs.error} onRetry={() => catalogs.refetch()} />
  {:else if items.length === 0 && !catalogs.hasNextPage}
    <Empty title={m.explorerNone()} body={m.folderEmptyBody()} icon="db" />
  {:else}
    <ul class="e-list" aria-label={m.explorerCatalogs()}>
      {#each items as c (c.id)}
        <li>
          {#if c.kind === "foreign"}
            <a href={resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: pathOf([c.name]) })}>{c.name}</a>
            <span class="k-badge">{x.external()}</span>
          {:else}
            <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: pathOf([c.name]) })}>{c.name}</a>
          {/if}
          {#if c.comment}<span class="e-note">{c.comment}</span>{/if}
        </li>
      {/each}
    </ul>
    <More list={catalogs} label={m.folderMore()} />
  {/if}

  {#if linked.length > 0}
    <h2>{x.connections()}</h2>
    <ul class="e-list" aria-label={x.connections()}>
      {#each linked as c (c.id)}
        <li>
          <a href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: c.id })}>{c.name}</a>
        </li>
      {/each}
    </ul>
    <More list={connections} label={m.folderMore()} />
  {:else if connectionsFailed}
    <h2>{x.connections()}</h2>
    <ErrorState error={connections.error} onRetry={() => connections.refetch()} />
  {/if}
</div>

<style>
  .e-list {
    display: grid;
    gap: var(--space-2);
    padding: 0;
    list-style: none;
  }
  .e-list li {
    display: flex;
    gap: var(--space-3);
    align-items: baseline;
  }
  .e-note {
    color: var(--muted);
  }
</style>
