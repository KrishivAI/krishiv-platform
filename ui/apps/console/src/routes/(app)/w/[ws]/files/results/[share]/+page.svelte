<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A shared result: who shared it, when it ran, when it ends, and its rows. The rows are read page by page from the copy and
     are dropped with the page. An administrator who is neither the sharer nor listed sees the details without the rows. -->
<script lang="ts">
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { endText } from "#lib/access/ends.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { numberText } from "#lib/alerts/text.ts";
  import { ApiError } from "#lib/api/client.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/resultshare.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { reasonText, resultQuery, rowsQuery } from "#lib/share/results.ts";
  import { heldRows } from "#lib/sql/model.ts";
  import ResultGrid from "#lib/sql/ResultGrid.svelte";
  import "#lib/sql/sql.css";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const share = $derived(page.params.share ?? "");
  const one = createQuery(() => resultQuery(ws, share));
  // Only the sharer and the listed people are given the columns, and only they may read rows.
  const reader = $derived(one.data?.columns !== undefined && one.data.columns !== null);
  const rows = createInfiniteQuery(() => rowsQuery(ws, share, reader && one.data?.state === "ready"));
  const pages = $derived(rows.data?.pages ?? []);
  const held = $derived(heldRows(pages).rows);
  const columns = $derived(pages[0]?.columns ?? []);
  const status = (e: unknown) => (e instanceof ApiError ? e.status : 0);
  // 410 on a page: the share ended while it was being read. What was read is taken off the screen too.
  const over = $derived(one.data?.state === "ended" || status(one.error) === 410 || status(rows.error) === 410);
  const title = $derived(one.data?.title ?? m.pageMissing());
  const total = $derived(one.data?.row_count ?? undefined);
</script>

<svelte:head><title>{title} · {ws} · {f.productName()}</title></svelte:head>

<div class="k-page">
  {#if one.isPending}
    <Loading lines={6} />
  {:else if status(one.error) === 404}
    <Empty title={m.pageMissing()} body={m.pageMissingBody()} icon="users">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/files/shared-with-me", { ws })}>{m.pageBack()}</a>
      {/snippet}
    </Empty>
  {:else if one.isError && !over}
    <ErrorState read error={one.error} onRetry={() => one.refetch()} />
  {:else}
    <PageHead {title} back={{ href: resolve("/(app)/w/[ws]/files/shared-with-me", { ws }), label: m.pageBack() }} />
    {#if one.data}
      <p class="muted facts">
        <span>{m.pageBy({ name: nameOf(one.data.shared_by) })}</span>
        <span>{m.pageRan({ when: endText(one.data.ran_at) })}</span>
        {#if !over}<span>{m.pageEnds({ when: endText(one.data.ends_at) })}</span>{/if}
        {#if total !== undefined}
          <span>{total === 1 ? m.pageOneRow() : m.pageRows({ n: numberText(total, locale()) })}</span>
        {/if}
      </p>
    {/if}
    {#if over}
      <Empty title={m.pageEnded()} body={one.data?.end_reason ? reasonText(one.data) : m.pageEndedBody()} icon="info" />
    {:else if one.data?.state === "copying"}
      <Empty title={m.pageCopying()} body={m.pageCopyingBody()} icon="info" />
    {:else if one.data?.state === "failed"}
      <Empty title={m.pageFailed()} body={reasonText(one.data)} icon="info" />
    {:else if !reader}
      <p>{m.pageOnlyDetails()}</p>
    {:else if rows.isPending}
      <Loading lines={6} />
    {:else if rows.isError && !rows.isFetchNextPageError}
      <ErrorState read error={rows.error} onRetry={() => rows.refetch()} />
    {:else if held.length === 0}
      <Empty title={m.pageNoRows()} body={m.pageNoRowsBody()} icon="info" />
    {:else}
      <p class="muted">{m.pageAsOf()}</p>
      <ResultGrid {columns} rows={held} label={m.pageGrid()} rowCount={total ?? -1} />
      <More list={rows} label={m.pageMore()} />
    {/if}
  {/if}
</div>

<style>
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-4);
    overflow-wrap: anywhere;
  }
</style>
