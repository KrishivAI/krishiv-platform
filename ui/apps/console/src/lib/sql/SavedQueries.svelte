<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Queries and notebooks", under the tables: the saved queries by title, then the query files (once the server
     opens them) and notebooks at the top of My files; an open notebook that lies elsewhere comes first. Each is a link to its page; the open one is marked. Loaded after the editor. -->
<script lang="ts">
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { filesQuery, levelOf } from "#lib/catalog/files.ts";
  import { lookupQuery } from "#lib/catalog/objects.ts";
  import { savedQueriesQuery } from "#lib/dashboards/edit-queries.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import * as q from "#lib/i18n/gen/sql.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { encodePath, MY_FILES } from "./saved.ts";
  import { savedQueryPath } from "./saved-query.ts";
  import { MY_FILES_SERVED } from "./served.ts";

  let {
    ws,
    active,
    openFile,
    openName,
    bare = false,
    onleave,
  }: {
    ws: string;
    /** The open query: a file of My files, `query:<name>`, or "" for a new one. */
    active: string;
    /** The open notebook's file id. */
    openFile?: string;
    /** Its name, for a notebook that is not at the top of My files. */
    openName?: string | undefined;
    /** Without its own heading, where the section around it has one. */
    bare?: boolean;
    /** A row was followed (the drawer closes). */
    onleave?: () => void;
  } = $props();

  const id = $props.id();
  const queries = createQuery(() => savedQueriesQuery(ws));
  // Not everyone has My files: without it only the saved queries are listed.
  const home = createQuery(() => ({ ...lookupQuery(ws, MY_FILES, "volume"), retry: false }));
  const volume = $derived(home.data?.items[0]?.id);
  const files = createInfiniteQuery(() => ({
    ...filesQuery(ws, volume ?? "", ""),
    enabled: volume !== undefined,
    retry: false,
  }));

  const OPENS = MY_FILES_SERVED ? /\.(sql|ipynb)$/i : /\.ipynb$/i;
  const mine = $derived(levelOf(files.data?.pages ?? [], "").files.filter((f) => OPENS.test(f.path)));
  const elsewhere = $derived(
    openFile !== undefined && openName !== undefined && !mine.some((f) => f.file_id === openFile)
      ? { id: openFile, name: openName }
      : undefined,
  );
  const none = $derived(
    !elsewhere &&
      queries.isSuccess &&
      queries.data.length === 0 &&
      mine.length === 0 &&
      !files.isLoading &&
      !files.hasNextPage,
  );

  // A new query became a file since the list was read.
  $effect(() => {
    const path = active;
    if (!MY_FILES_SERVED || !path.endsWith(".sql") || path.includes("/")) return;
    untrack(() => {
      if (files.isSuccess && !files.hasNextPage && !mine.some((f) => f.path === path)) void files.refetch();
    });
  });

  const sql = (path: string) => resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) });
  const notebook = (id: string) => resolve("/(app)/w/[ws]/notebooks/[file]", { ws, file: id });
</script>

{#snippet row(href: string, icon: "code" | "file", name: string, open: boolean)}
  <li>
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- every caller resolves it -->
    <a class="k-tree-item" {href} aria-current={open ? "page" : undefined} title={name} onclick={() => onleave?.()}>
      <Icon name={icon} small /><span class="nm">{name}</span>
    </a>
  </li>
{/snippet}

<section
  class={["sqlx-qs", bare && "sqlx-qs--bare"]}
  aria-label={bare ? m.queries() : undefined}
  aria-labelledby={bare ? undefined : `${id}-t`}
>
  {#if !bare}<div class="sqlx-side-h">
      <h2 id="{id}-t">{m.queries()}</h2>
      <a
        class="k-btn k-btn--sm k-btn--icon k-btn--ghost"
        href={resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}
        aria-label={m.newQuery()}
        title={m.newQuery()}
        onclick={() => onleave?.()}
      >
        <Icon name="plus" small />
      </a>
    </div>{/if}
  {#if queries.isError}
    <p class="sqlx-qs-n">
      <span role="alert">{m.queriesFailed()}</span>
      <button type="button" class="k-btn k-btn--sm" onclick={() => void queries.refetch()}>{m.queriesRetry()}</button>
    </p>
  {:else if none}
    <p class="sqlx-qs-n">{m.queriesNone()}</p>
  {/if}
  <ul>
    {#each queries.data ?? [] as q (q.id)}
      {@const path = savedQueryPath(q.name)}
      {@render row(sql(path), "code", q.title || q.name, path === active)}
    {/each}
    {#if elsewhere}{@render row(notebook(elsewhere.id), "file", elsewhere.name, true)}{/if}
    {#each mine as f (f.path)}
      {#if /\.ipynb$/i.test(f.path)}
        {@render row(notebook(f.file_id), "file", f.path.replace(/\.ipynb$/i, ""), f.file_id === openFile)}
      {:else}
        {@render row(sql(f.path), "file", f.path, f.path === active)}
      {/if}
    {/each}
  </ul>
  {#if files.hasNextPage}
    <button
      type="button"
      class="k-btn k-btn--sm k-btn--ghost"
      disabled={files.isFetchingNextPage}
      onclick={() => void files.fetchNextPage()}
    >
      {q.treeShowMore()}
    </button>
  {/if}
</section>
