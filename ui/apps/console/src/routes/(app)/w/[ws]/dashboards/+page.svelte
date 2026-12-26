<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Dashboards, `/w/{ws}/dashboards`: the dashboards the person may read, newest change first, with "Mine only" in the
     address. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData } from "@tanstack/svelte-query";
  import type { DashboardSummary } from "#lib/dashboards/document.ts";
  import { dashboardsQuery } from "#lib/dashboards/queries.ts";
  import { isMe } from "#lib/dashboards/text.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const list = createInfiniteQuery(() => ({ ...dashboardsQuery(ws, mine), placeholderData: keepPreviousData }));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("dashboard") ?? false);
  const rows = $derived(list.data?.pages.flatMap((p) => p.items));
  const now = Date.now();
  let creating = $state(false);
  /** The form is loaded the first time it is asked for, and stays. */
  let asked = $state(false);
  // "+ New" opens the form here. The address then loses the parameter, so a reload does not open it again.
  $effect(() => {
    if (!canCreate || page.url.searchParams.get("new") !== "dashboard") return;
    creating = asked = true;
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }), { replace: true, reset: false });
  });

  function setMine(on: boolean) {
    const search = on ? "?owner=me" : "";
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/dashboards", { ws }) + search, { replace: true, reset: false });
  }

  const columns: TableColumn<DashboardSummary>[] = $derived([
    {
      id: "title",
      name: m.colTitle(),
      kind: "lead",
      show: "always",
      text: (d) => d.title || d.name,
      href: (d) => resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: d.id }),
    },
    {
      id: "owner",
      name: m.colOwner(),
      text: (d) => (isMe(d.created_by, me.data?.id) ? m.you() : d.created_by.name),
    },
    { id: "updated", name: m.colUpdated(), text: (d) => startedText(d.updated_at, now, locale()) },
  ]);
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <h1>{m.title()}</h1>
    <div class="actions">
      <details class="k-help">
        <summary aria-label={m.helpLabel()}><Icon name="info" small /></summary>
        <p>{m.help()}</p>
      </details>
      {#if canCreate}
        <button class="k-btn k-btn--primary" onclick={() => (creating = asked = true)}>
          <Icon name="plus" small />{m.newDashboard()}
        </button>
      {/if}
    </div>
  </div>
  <LazyTable
    label={m.listLabel()}
    id="dashboards"
    key={(d: DashboardSummary) => d.id}
    {columns}
    list={{
      rows,
      complete: false,
      loading: list.isFetchingNextPage || list.isPlaceholderData,
      error: list.error ?? undefined,
      retry: () => void (list.isFetchNextPageError ? list.fetchNextPage() : list.refetch()),
      more: list.hasNextPage ? () => void list.fetchNextPage() : undefined,
    }}
    clearFilters={mine ? () => setMine(false) : undefined}
  >
    {#snippet filters()}
      <label class="c-filter db-mine">
        <input type="checkbox" checked={mine} onchange={(e) => setMine(e.currentTarget.checked)} />
        {m.filterMine()}
      </label>
    {/snippet}
    {#snippet empty()}<Empty title={m.emptyTitle()} body={m.emptyBody()} icon="dash" />{/snippet}
  </LazyTable>
  {#if asked}
    {#await import("#lib/dashboards/NewDashboard.svelte") then { default: NewDashboard }}
      <NewDashboard {ws} bind:open={creating} />
    {:catch error}
      <ErrorState {error} onRetry={() => location.reload()} />
    {/await}
  {/if}
</div>
