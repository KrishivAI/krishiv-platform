<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity, Alerts: what state each alert is in, when it was last evaluated and whose it is. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/dashboards/dashboards.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { readAlert, type AlertObject } from "#lib/alerts/document.ts";
  import NotScheduled from "#lib/alerts/NotScheduled.svelte";
  import { alertsQuery } from "#lib/alerts/queries.ts";
  import { alertView } from "#lib/alerts/state.ts";
  import { conditionText } from "#lib/alerts/text.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/alerts.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(page.url.searchParams.get("owner") === "me");
  const list = createInfiniteQuery(() => ({ ...alertsQuery(ws, mine), placeholderData: keepPreviousData }));
  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("alert") ?? false);
  const rows = $derived(list.data?.pages.flatMap((p) => p.items));
  const now = Date.now();

  function setMine(on: boolean) {
    const search = on ? "?owner=me" : "";
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/alerts", { ws }) + search, { replace: true, reset: false });
  }
  const who = (p: AlertObject["created_by"]) => (p.kind === "person" && p.id === me.data?.id ? m.you() : p.name);
  const conditionOf = (a: AlertObject): string | undefined => {
    const { condition } = readAlert(a.document);
    return condition ? conditionText(condition, locale()) : undefined;
  };

  const columns: TableColumn<AlertObject>[] = $derived([
    {
      id: "title",
      name: m.colTitle(),
      kind: "lead",
      show: "always",
      text: (a) => readAlert(a.document).title || a.name,
      href: (a) => resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: a.id }),
    },
    { id: "state", name: m.colState(), kind: "state", show: "always", cell: stateCell },
    {
      id: "evaluated",
      name: m.colEvaluated(),
      text: (a) => (a.last_evaluated_at ? startedText(a.last_evaluated_at, now, locale()) : m.never()),
    },
    { id: "owner", name: m.colOwner(), text: (a) => who(a.created_by) },
    { id: "condition", name: m.colCondition(), wide: true, text: conditionOf },
    { id: "runs-as", name: m.colRunsAs(), wide: true, text: (a) => who(a.run_as) },
  ]);
</script>

{#snippet stateCell(a: AlertObject)}
  {@const state = alertView(a)}
  <span class={badgeClass(state.tone)}>{state.word}</span>
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  {#snippet create()}
    <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/alerts/new", { ws })}>
      <Icon name="plus" small />{m.newAlert()}
    </a>
  {/snippet}
  <AreaHead
    {ws}
    entry="activity"
    current="alerts"
    title={m.title()}
    lead={m.intro()}
    help={m.rules()}
    actions={canCreate ? create : undefined}
  />
  <div class="notice"><NotScheduled /></div>
  <LazyTable
    label={m.listLabel()}
    id="activity-alerts"
    key={(a: AlertObject) => a.id}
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
    {#snippet empty()}<Empty title={m.emptyTitle()} body={m.emptyBody()} icon="bell" />{/snippet}
  </LazyTable>
</div>

<style>
  .notice {
    margin-bottom: var(--space-3);
  }
</style>
