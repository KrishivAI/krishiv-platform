<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Files page: `/w/{ws}/files`, the person's own volume ("My files") and the others they may read, and
     `/w/{ws}/files/{cat}/{sch}/{volume}`, the files of one (`?prefix=` is the open folder). The address holds names,
     as in Catalog. From 1,024 pixels the volumes stand beside the files; below that each address shows one of the
     two. -->
<script lang="ts">
  import { MediaQuery } from "svelte/reactivity";
  import { page } from "$app/state";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import { keepsVersions, lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { objectQuery } from "#lib/catalog/queries.ts";
  import { MY_FILES, placesOf, placesQuery } from "#lib/files/places.ts";
  import DataHead from "#lib/frame/DataHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/filespage.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as shareTab from "#lib/i18n/gen/share-tab.ts";
  import * as sh from "#lib/i18n/gen/share.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ShareActions from "#lib/share/ShareActions.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const filesView = () => import("#lib/catalog/FilesView.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const tab = $derived(openTab(page.url, ["files", "access"]));

  const ws = $derived(page.params.ws ?? "");
  const parts = $derived(addressParts(page.url.pathname, "files"));
  const chosen = $derived((page.params.volume ?? "") !== "");
  /** The volume's dotted name; undefined when the address cannot be one (a volume's name has three parts). */
  const name = $derived(parts.length === 3 ? addressName(parts) : undefined);
  const narrow = new MediaQuery("(max-width: 1023px)");
  const listed = $derived(!narrow.current || !chosen);

  const places = createInfiniteQuery(() => ({ ...placesQuery(ws), enabled: listed }));
  /** The person's own volume. Not every person has one, and one that cannot be read must not cost them the others. */
  const mine = createQuery(() => ({ ...lookupQuery(ws, MY_FILES, "volume"), retry: false }));
  const own = $derived(mine.data?.items[0]);
  const volumes = $derived(placesOf(places.data?.pages ?? [], own));
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, name ?? "", "volume"),
    enabled: name !== undefined,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  /** The volume itself: the lookup does not say whether it keeps versions, which a delete must know first. */
  const volume = createQuery(() => ({ ...objectQuery(ws, found?.id ?? ""), enabled: found !== undefined }));

  /** A volume the person may only ask for. */
  const offer = $derived(volume.data ? undefined : (offerOf(lookup.error) ?? offerOf(volume.error)));

  let view = $state<{ open: (prefix: string) => void }>();
  const pathOf = (names: string[]) => names.map(encodeURIComponent).join("/");
  /** The open volume's own place leads back to its root: the address alone would leave the open folder on screen. */
  function again(e: MouseEvent) {
    if (!view || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    view.open("");
  }
</script>

<svelte:head>
  <title>{chosen ? (parts.at(-1) ?? "") : f.menuFiles()} · {inWorkspace(ws)}{f.productName()}</title>
</svelte:head>
<div class="k-page">
  <DataHead {ws} current="files" />
  {#if listed}
    <nav class="row places" aria-label={sh.listPlaces()}>
      <a href={resolve("/(app)/w/[ws]/files/shared-with-me", { ws })}>{sh.withMe()}</a>
      <a href={resolve("/(app)/w/[ws]/files/shared-by-me", { ws })}>{sh.byMe()}</a>
    </nav>
  {/if}
  <div class="fp" class:fp-two={chosen || volumes.length > 0}>
    {#if listed}
      <nav class="fp-places" aria-label={m.filesPlaces()}>
        {#if volumes.length > 0}
          <ul>
            {#each volumes as v (v.id)}
              {@const at = nameParts(v.full_name)}
              {@const here = v.id === found?.id}
              <li>
                <a
                  href={resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: pathOf(at) })}
                  aria-current={here ? "page" : undefined}
                  onclick={here ? again : undefined}
                >
                  <span class="fp-name">{v.mine ? m.filesMine() : at.at(-1)}</span>
                  <span class="fp-in">{v.mine ? v.full_name : at.slice(0, -1).join(".")}</span>
                </a>
              </li>
            {/each}
          </ul>
        {/if}
        {#if places.isPending || (volumes.length === 0 && mine.isPending)}
          <Loading stage={m.filesReading()} />
        {:else if places.isError && !places.isFetchNextPageError}
          <ErrorState read error={places.error} onRetry={() => places.refetch()} />
        {:else}
          {#if volumes.length === 0 && places.hasNextPage}
            <Empty title={m.filesNoVolumesSoFar()} body={m.filesNoVolumesSoFarBody()} icon="folder" />
          {:else if volumes.length === 0}
            <Empty title={m.filesNoVolumes()} body={m.filesNoVolumesBody()} icon="folder" />
          {/if}
          <More list={places} label={m.filesMoreSchemas()} />
        {/if}
      </nav>
    {/if}

    {#if chosen}
      <section class="fp-files" aria-labelledby="fp-volume">
        {#if narrow.current}
          <p><a href={resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" })}>{m.filesAllPlaces()}</a></p>
        {/if}
        <div class="fp-head">
          <h2 id="fp-volume">{found?.full_name ?? parts.join(".")}</h2>
          {#if found}
            <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: pathOf(parts) })}>{m.filesInCatalog()}</a>
            {#key found.id}<ShareActions {ws} object={`volume/${found.id}`} name={found.full_name} />{/key}
          {/if}
        </div>
        {#if found}
          <Tabs
            tabs={[
              { id: "files", label: f.menuFiles() },
              { id: "access", label: shareTab.access() },
            ]}
            current={tab}
            label={shareTab.tabsLabel()}
            drops={["prefix"]}
          />
        {/if}
        {#if name === undefined}
          <Empty title={m.filesNotFound()} body={m.filesNotFoundBody()} icon="folder" />
        {:else if lookup.isPending}
          <Loading />
        {:else if offer}
          <Refused {ws} {offer} heading={2} />
        {:else if lookup.isError || !found}
          <ErrorState read error={lookup.error} title={m.filesNotFound()} onRetry={() => lookup.refetch()} />
        {:else if volume.isPending}
          <Loading />
        {:else if volume.isError && !volume.data}
          <ErrorState read error={volume.error} onRetry={() => volume.refetch()} />
        {:else}
          {#if tab === "access"}
            <Lazy load={accessTab} loading={Loading}>
              {#snippet children(AccessTab)}
                <AccessTab {ws} object="volume/{found.id}" name={found.full_name} />
              {/snippet}
            </Lazy>
          {:else}
            {#await filesView()}
              <Loading />
            {:then { default: FilesView }}
              {#key found.id}<FilesView
                  bind:this={view}
                  {ws}
                  vol={found.id}
                  name={parts.at(-1) ?? ""}
                  fullName={found.full_name}
                  versioned={keepsVersions(volume.data?.details)}
                  emptyBody={found.id === own?.id ? m.filesMineEmptyBody() : undefined}
                />{/key}
            {:catch error}
              <ErrorState read {error} />
            {/await}
          {/if}
        {/if}
      </section>
    {:else if listed && !narrow.current && volumes.length > 0}
      <Empty title={m.filesPick()} body={m.filesPickBody()} icon="folder" />
    {/if}
  </div>
</div>

<style>
  /* Padding, so that the links are large enough to press and stand clear of what follows. */
  .places {
    margin-bottom: var(--space-3);
  }
  .places a {
    padding-block: var(--space-1);
  }
  .fp {
    display: grid;
    gap: var(--space-6);
    align-items: start;
  }
  /* Here and not in the script, which hears of a new width only after the page was laid out at it. The same width as `narrow`. */
  @media not (max-width: 1023px) {
    .fp-two {
      grid-template-columns: minmax(200px, 280px) minmax(0, 1fr);
    }
  }
  .fp-places ul {
    display: grid;
    gap: var(--space-2);
    margin: 0 0 var(--space-3);
    padding: 0;
    list-style: none;
  }
  .fp-places li a {
    display: grid;
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    color: var(--text);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  .fp-places li a:hover {
    border-color: var(--border-strong);
  }
  .fp-places li a[aria-current="page"] {
    border-color: var(--gold);
    background: var(--surface);
  }
  .fp-in {
    color: var(--muted);
    font-size: var(--t-data);
  }
  .fp-files {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .fp-head {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2) var(--space-4);
    align-items: baseline;
  }
  .fp-head h2 {
    margin: 0;
    font-size: var(--t-section);
    overflow-wrap: anywhere;
  }
</style>
