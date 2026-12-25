<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog's or a schema's page under the lookup: its owner, comment and
     creation, then what it holds (a catalog's schemas, a schema's objects), each a link to its own page. The lists
     are already what the caller may USE or READ (hidden means absent), so the page shows each answer as it is.
     Its grants follow (GrantsView, its own chunk); storage of a folder comes later. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import { addressName } from "./address.ts";
  import { catalogQuery, droppedSearch, schemaQuery } from "./objects.ts";
  import { objectsQuery, ownerQuery, ownerText, schemasQuery } from "./queries.ts";

  let { ws, kind, id, parts }: { ws: string; kind: "catalog" | "schema"; id: string; parts: string[] } = $props();

  const catalog = createQuery(() => ({ ...catalogQuery(ws, id), enabled: kind === "catalog", retry: false }));
  const schema = createQuery(() => ({ ...schemaQuery(ws, id), enabled: kind === "schema", retry: false }));
  // A registered database has no ids below its catalog: its own page lists it.
  const foreign = $derived(catalog.data?.kind === "foreign");
  $effect(() => {
    if (foreign)
      void goto(
        resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: encodeURIComponent(parts[0] ?? "") }),
        {
          replaceState: true,
        },
      );
  });
  const own = $derived(kind === "catalog" ? catalog : schema);
  const owner = createQuery(() => ownerQuery(ws, own.data && !foreign ? { kind, id } : undefined));
  const schemas = createInfiniteQuery(() => ({ ...schemasQuery(ws, id), enabled: kind === "catalog" && !foreign }));
  const objects = createInfiniteQuery(() => ({ ...objectsQuery(ws, id), enabled: kind === "schema" }));
  const list = $derived(kind === "catalog" ? schemas : objects);
  type Child = { id: string; name: string; kind?: string; personal_of?: string | null };
  const children = $derived<Child[]>(
    kind === "catalog"
      ? (schemas.data?.pages.flatMap((p) => p.items) ?? [])
      : (objects.data?.pages.flatMap((p) => p.items) ?? []),
  );

  /** A child's address below this page: each name part encoded, never joined with dots. */
  const pathOf = (name: string) => [...parts, name].map(encodeURIComponent).join("/");

  /** Recently deleted, only what was dropped directly in this catalog or schema (`parent`: it is live). */
  const deletedHref = $derived(
    resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" }) +
      droppedSearch({ parent: id, name: addressName(parts) }),
  );

  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? when.format(t) : iso;
  };

  // Loaded when first shown.
  const grantsView = () => import("./GrantsView.svelte");
</script>

{#if own.isPending || foreign}
  <Loading />
{:else if own.isError}
  <ErrorState read error={own.error} title={m.objectNotFound()} onRetry={() => own.refetch()} />
{:else}
  <div class="f-head">
    <p class="f-meta" aria-busy={owner.isLoading}>
      {m.folderMeta({ kind, owner: ownerText(owner, own.data.owner), when: dateText(own.data.created_at) })}
    </p>
    <p class="f-meta">{own.data.comment ?? m.commentNone()}</p>
    <p class="f-meta">
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- Recently deleted resolved, plus its query string -->
      <a href={deletedHref}>{m.folderDeleted()}</a>
    </p>
  </div>

  <h2>{kind === "catalog" ? m.folderSchemas() : m.folderObjects()}</h2>
  {#if list.isPending}
    <Loading />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if children.length === 0 && !list.hasNextPage}
    <Empty
      title={kind === "catalog" ? m.folderNoSchemas() : m.folderNoObjects()}
      body={m.folderEmptyBody()}
      icon="db"
    />
  {:else}
    <ul class="f-list" aria-label={kind === "catalog" ? m.folderSchemas() : m.folderObjects()}>
      {#each children as c (c.id)}
        <li>
          <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: pathOf(c.name) })}>{c.name}</a>
          {#if c.kind}<span class="k-badge">{c.kind}</span>{/if}
          {#if c.personal_of}<span class="k-badge">{m.folderPersonal()}</span>{/if}
        </li>
      {/each}
    </ul>
    <More {list} label={m.folderMore()} />
  {/if}

  <h2>{m.tabGrants()}</h2>
  <Lazy load={grantsView} loading={Loading}>
    {#snippet children(GrantsView)}
      <GrantsView {ws} object="{kind}/{id}" />
    {/snippet}
  </Lazy>
{/if}

<style>
  .f-head {
    display: grid;
    gap: var(--space-1);
    margin-bottom: var(--space-4);
  }
  .f-meta {
    margin: 0;
  }
  .f-list {
    display: grid;
    gap: var(--space-2);
    padding: 0;
    list-style: none;
  }
  .f-list li {
    display: flex;
    gap: var(--space-2);
    align-items: center;
  }
</style>
