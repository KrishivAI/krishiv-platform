<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog's or a schema's page under its head: its owner, creation and comment, then what it holds (a catalog's
     schemas, a schema's objects), each a link to its own page, and who has access. The lists are already what the
     caller may USE or READ (hidden means absent), so the page shows each answer as it is. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import ReadError from "./ReadError.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";
  import { addressName } from "./address.ts";
  import { kindName } from "./kindnames.ts";
  import { catalogQuery, schemaQuery } from "./objects.ts";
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
  type Child = {
    id: string;
    name: string;
    kind?: string;
    comment?: string | null;
    created_at: string;
    updated_at?: string;
    personal_of?: string | null;
  };
  const children = $derived<Child[]>(
    kind === "catalog"
      ? (schemas.data?.pages.flatMap((p) => p.items) ?? [])
      : (objects.data?.pages.flatMap((p) => p.items) ?? []),
  );

  /** A child's address below this page: each name part encoded, never joined with dots. */
  const pathOf = (name: string) => [...parts, name].map(encodeURIComponent).join("/");
  /** A function may share its name with a table, which comes first at that address: it says its kind. */
  const childHref = (c: Child) =>
    resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: pathOf(c.name) }) +
    (c.kind === "function" ? "?kind=function" : "");

  const tab = $derived(openTab(page.url, ["contents", "grants"]));
  const contents = $derived(kind === "catalog" ? m.folderSchemas() : m.folderObjects());

  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? when.format(t) : iso;
  };

  // Loaded when first shown.
  const accessTab = () => import("#lib/share/AccessTab.svelte");
</script>

{#if own.isPending || foreign}
  <Loading />
{:else if own.isError}
  <ReadError {ws} error={own.error} onRetry={() => own.refetch()} />
{:else}
  <div aria-busy={owner.isLoading}>
    <Facts
      items={[
        { label: m.factOwner(), value: ownerText(owner, own.data.owner) },
        { label: m.factCreated(), value: dateText(own.data.created_at) },
      ]}
    />
  </div>
  {#if own.data.comment}<p class="f-comment">{own.data.comment}</p>{/if}
  <Tabs
    label={m.tabsLabel()}
    tabs={[
      { id: "contents", label: contents },
      { id: "grants", label: m.tabGrants() },
    ]}
    current={tab}
  />

  {#if tab === "grants"}
    <Lazy load={accessTab} loading={Loading}>
      {#snippet children(AccessTab)}
        <AccessTab {ws} object="{kind}/{id}" name={addressName(parts) ?? ""} />
      {/snippet}
    </Lazy>
  {:else if list.isPending}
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
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--rows" aria-label={contents}>
        <thead>
          <tr>
            <th scope="col">{m.listName()}</th>
            {#if kind === "schema"}<th scope="col">{m.listType()}</th>{/if}
            <th scope="col">{m.listComment()}</th>
            <th scope="col">{kind === "schema" ? m.factUpdated() : m.listCreated()}</th>
          </tr>
        </thead>
        <tbody>
          {#each children as c (c.id)}
            <tr>
              <td class="lead">
                <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved in childHref, with the kind a function needs -->
                <a href={childHref(c)}>{c.name}</a>
                {#if c.personal_of}<span class="k-badge">{m.folderPersonal()}</span>{/if}
              </td>
              {#if kind === "schema"}<td>{kindName(c.kind ?? "")}</td>{/if}
              <td>{c.comment ?? ""}</td>
              <td data-label={kind === "schema" ? m.factUpdated() : m.listCreated()}>
                {dateText(c.updated_at ?? c.created_at)}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More {list} label={m.folderMore()} />
  {/if}
{/if}

<style>
  .f-comment {
    margin: 0 0 var(--space-4);
    max-width: var(--w-text);
    overflow-wrap: anywhere;
  }
</style>
