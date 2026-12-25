<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog, schema or object page, `/w/{ws}/catalog/{cat}[/{sch}[/{obj}]]`. The
     address holds names; the page reads the lookup once for the id, then the object (or the catalog or
     schema) by id. A table and a function may share a name: the first (relations come first) is
     shown, the others are links with `?kind=`. -->
<script lang="ts">
  import { afterNavigate } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { addressName, addressParts, lookupQuery } from "#lib/catalog/objects.ts";
  import ObjectView from "#lib/catalog/ObjectView.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ShareActions from "#lib/share/ShareActions.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const segments = $derived(addressParts(page.url.pathname));
  const name = $derived(addressName(segments));
  // No catalog's name starts with "__", so these addresses are the workspace's branches, Recently deleted and
  // the new table from a file.
  const branches = $derived(page.params.path === "__branches");
  const deleted = $derived(page.params.path === "__deleted");
  const newTable = $derived(page.params.path === "__new-table");
  const kind = $derived(page.url.searchParams.get("kind") ?? undefined);
  // An object dropped here: its name leads nowhere now, and is not looked up again while the page says so.
  let gone = $state(false);
  afterNavigate(() => (gone = false));
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, name ?? "", kind),
    enabled: name !== undefined && !gone && !branches && !deleted && !newTable,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  const others = $derived(lookup.data?.items.slice(1) ?? []);

  // Loaded when first shown.
  const branchesPage = () => import("#lib/catalog/BranchesPage.svelte");
  const deletedPage = () => import("#lib/catalog/DeletedPage.svelte");
  const newTablePage = () => import("#lib/catalog/NewTablePage.svelte");
  const folderView = () => import("#lib/catalog/FolderView.svelte");
</script>

<svelte:head>
  <title
    >{branches ? m.tabBranches() : deleted ? m.deletedTitle() : newTable ? m.newTableTitle() : segments.at(-1)} · {ws} · {f.productName()}</title
  >
</svelte:head>
{#if branches}
  <Lazy load={branchesPage} loading={Loading}>
    {#snippet children(BranchesPage)}
      <BranchesPage {ws} />
    {/snippet}
  </Lazy>
{:else if deleted}
  <Lazy load={deletedPage} loading={Loading}>
    {#snippet children(DeletedPage)}
      {#key ws}<DeletedPage {ws} />{/key}
    {/snippet}
  </Lazy>
{:else if newTable}
  <Lazy load={newTablePage} loading={Loading}>
    {#snippet children(NewTablePage)}
      {#key ws}<NewTablePage {ws} />{/key}
    {/snippet}
  </Lazy>
{:else}
  <div class="k-page">
    <div class="k-page-head">
      <h1>{found?.full_name ?? segments.join(".")}</h1>
      {#if found}
        {@const object = `${found.kind}/${found.id}`}
        <div class="actions">
          {#key object}<ShareActions {ws} {object} name={found.full_name} />{/key}
        </div>
      {/if}
    </div>
    {#if others.length > 0}
      <p>
        {m.alsoNamed()}
        {#each others as o (o.id)}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page, plus its own query string -->
          <a href={`?kind=${encodeURIComponent(o.kind)}`}>{o.kind}</a>
        {/each}
      </p>
    {/if}
    {#if name === undefined}
      <Empty title={m.objectNotFound()} body="" icon="db" />
    {:else if lookup.isPending}
      <Loading />
    {:else if lookup.isError || !found}
      <ErrorState read error={lookup.error} title={m.objectNotFound()} onRetry={() => lookup.refetch()} />
    {:else if found.kind === "catalog" || found.kind === "schema"}
      {@const kind = found.kind}
      <!-- Its own chunk: a table's page, the one opened most, does not load it. -->
      <Lazy load={folderView} loading={Loading}>
        {#snippet children(FolderView)}
          {#key found.id}<FolderView {ws} {kind} id={found.id} parts={segments} />{/key}
        {/snippet}
      </Lazy>
    {:else}
      {#key found.id}<ObjectView {ws} id={found.id} ondropped={() => (gone = true)} />{/key}
    {/if}
  </div>
{/if}
