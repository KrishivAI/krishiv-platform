<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Materialized views, `/w/{ws}/pipelines/views`: those of every pipeline that the person may see, by name, with how
     each stands. Compute time and queries are there for who manages it. The search and the kind are in the address. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { ago } from "#lib/ago.ts";
  import { stateText } from "#lib/catalog/datasets.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as updates from "#lib/i18n/gen/datasetupdates.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/pipelines-views.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { methodText } from "#lib/pipelines/refresh-text.ts";
  import { type DatasetSummary, kindOf, KINDS, kindText, viewHref, viewsQuery } from "#lib/pipelines/views.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const IDLE_POLL_MS = 60_000;
  const ws = $derived(page.params.ws ?? "");
  const kind = $derived(kindOf(page.url.searchParams.get("kind")));
  const q = $derived((page.url.searchParams.get("q") ?? "").slice(0, 320));

  type Pages = { pages: readonly { items: readonly DatasetSummary[] }[] };
  const list = createInfiniteQuery(() => ({
    ...viewsQuery(ws, { q, kind }),
    placeholderData: keepPreviousData,
    refetchInterval: (of: { state: { data?: Pages | undefined } }) =>
      of.state.data?.pages.some((p) => p.items.some((d) => d.refreshing)) ? LIVE_POLL_MS : IDLE_POLL_MS,
  }));
  const found = $derived(list.data?.pages.flatMap((p) => p.items));
  // A page of names that the person may not see comes back empty: the next one is read until there is a row or an end.
  const searching = $derived(found?.length === 0 && list.hasNextPage);
  $effect(() => {
    if (searching && !list.isFetching && !list.isFetchNextPageError) void list.fetchNextPage();
  });
  let now = $state.raw(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), IDLE_POLL_MS);
    return () => clearInterval(tick);
  });

  function filter(change: Record<string, string>) {
    // Not SvelteURLSearchParams: svelte/reactivity would land in the file that every page loads.
    const url = new URL(page.url.href);
    for (const [key, value] of Object.entries(change)) {
      if (value) url.searchParams.set(key, value);
      else url.searchParams.delete(key);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(url, { replace: true, reset: false });
  }

  // The field is ahead of the address by a pause in typing; a change of the address from elsewhere fills the field.
  let search = $state(page.url.searchParams.get("q") ?? "");
  let sent = page.url.searchParams.get("q") ?? "";
  $effect(() => {
    if (q === sent) return;
    sent = search = q;
  });
  $effect(() => {
    const text = search.trim();
    if (text === sent) return;
    const timer = setTimeout(() => {
      sent = text;
      filter({ q: text });
    }, 300);
    return () => clearTimeout(timer);
  });

  const when = (at: string | undefined) => at && ago(at, locale(), now);
  const columns: TableColumn<DatasetSummary>[] = $derived([
    {
      id: "name",
      name: m.colName(),
      kind: "lead",
      show: "always",
      text: (d) => d.full_name,
      href: (d) => viewHref(ws, d.full_name),
      cell: nameCell,
    },
    { id: "state", name: m.colState(), kind: "state", show: "always", cell: stateCell },
    { id: "updated", name: m.colUpdated(), text: (d) => when(d.last_refresh_at) ?? m.never() },
    { id: "method", name: m.colMethod(), wide: true, text: (d) => d.last_method && methodText(d.last_method) },
    {
      id: "compute",
      name: m.colCompute(),
      kind: "num",
      text: (d) =>
        d.usage?.refresh_compute_ms === undefined ? undefined : durationText(d.usage.refresh_compute_ms, locale()),
    },
    { id: "read", name: m.colRead(), text: (d) => when(d.usage?.last_read_at) },
    {
      id: "reads",
      name: m.colReads(),
      kind: "num",
      show: "optional",
      text: (d) => (d.usage?.reads === undefined ? undefined : new Intl.NumberFormat(locale()).format(d.usage.reads)),
    },
    { id: "pipeline", name: m.colPipeline(), wide: true, cell: pipelineCell },
    { id: "kind", name: m.kindLabel(), show: "optional", text: (d) => kindText(d.kind) },
  ]);
</script>

{#snippet nameCell(d: DatasetSummary)}
  {@const href = viewHref(ws, d.full_name)}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf encodes each part -->
  {#if href}<a class="k-row-link" {href}>{d.full_name}</a>{:else}{d.full_name}{/if}
{/snippet}
{#snippet stateCell(d: DatasetSummary)}
  {@const words = stateText(d.state)}
  <span class={badgeClass(words.tone)}>{words.text}</span>
  {#if d.refreshing && d.state !== "refreshing"}<span class={badgeClass("info")}>{updates.refreshing()}</span>{/if}
{/snippet}
{#snippet pipelineCell(d: DatasetSummary)}
  {#if d.pipeline}
    <a href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: d.pipeline.id })}>{d.pipeline.name}</a>
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={m.title()}
    help={m.help()}
    back={{ href: resolve("/(app)/w/[ws]/pipelines", { ws }), label: m.pipelines() }}
  />
  <LazyTable
    label={m.listLabel()}
    id="views"
    key={(d: DatasetSummary) => d.table}
    {columns}
    list={{
      rows: searching && !list.isError ? undefined : found,
      complete: false,
      loading: list.isFetchingNextPage || list.isPlaceholderData,
      error: list.error ?? undefined,
      retry: () => void (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch()),
      more: list.hasNextPage ? () => void list.fetchNextPage() : undefined,
    }}
    clearFilters={kind || q ? () => filter({ kind: "", q: "" }) : undefined}
  >
    {#snippet filters()}
      <FilterRow label={m.filterLabel()} bind:search searchLabel={m.searchLabel()} set={kind ? 1 : 0}>
        <label class="k-filter">
          <span>{m.kindLabel()}</span>
          <span class="k-select-wrap">
            <select
              class="k-select"
              value={kind ?? ""}
              onchange={(event) => filter({ kind: event.currentTarget.value })}
            >
              <option value="">{m.kindAny()}</option>
              {#each KINDS as k (k)}<option value={k}>{kindText(k)}</option>{/each}
            </select><Icon name="cd" small />
          </span>
        </label>
      </FilterRow>
    {/snippet}
    {#snippet empty()}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="pipe" />
    {/snippet}
  </LazyTable>
</div>
