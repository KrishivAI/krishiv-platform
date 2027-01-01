<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a registered database holds at one level: the database's schemas, a schema's tables, or a table's
     columns with the database's own row estimate. "Read the lists again" is REFRESH FOREIGN CATALOG: the server runs
     it at most once in ten seconds and says when the last one was. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import {
    foreignSchemasQuery,
    foreignTableQuery,
    foreignTablesQuery,
    needsCompute,
    type ForeignTable,
  } from "./external.ts";
  import { catalogQuery } from "./objects.ts";

  let { ws, cat, parts }: { ws: string; cat: string; parts: string[] } = $props();

  const client = useQueryClient();
  const sch = $derived(parts[1] ?? "");
  const tbl = $derived(parts[2] ?? "");
  const catalog = createQuery(() => catalogQuery(ws, cat));
  const external = $derived(catalog.data?.kind === "foreign");
  const schemas = createInfiniteQuery(() => ({
    ...foreignSchemasQuery(ws, cat),
    enabled: external && sch === "",
    retry: false,
  }));
  const tables = createInfiniteQuery(() => ({
    ...foreignTablesQuery(ws, cat, sch),
    enabled: external && sch !== "" && tbl === "",
    retry: false,
  }));
  const table = createQuery(() => ({
    ...foreignTableQuery(ws, cat, sch, tbl),
    enabled: external && tbl !== "",
    retry: false,
  }));
  const list = $derived(sch === "" ? schemas : tables);
  const shown = $derived(tbl === "" ? list : table);
  // A failed "Show more" keeps the rows already read; only the list view has one.
  const pagingFailed = $derived(tbl === "" && list.isFetchNextPageError);
  type Child = { id: string; name: string } & Partial<ForeignTable>;
  const children = $derived<Child[]>(
    sch === ""
      ? (schemas.data?.pages.flatMap((p) => p.items) ?? [])
      : (tables.data?.pages.flatMap((p) => p.items) ?? []),
  );
  const pathOf = (name: string) => [...parts, name].map(encodeURIComponent).join("/");
  const number = $derived(new Intl.NumberFormat(locale()));
  const time = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "medium" }),
  );
  const at = (iso: string) => time.format(Date.parse(iso));

  const about = (rows: number) => m.dbAbout({ rows: number.format(rows) });
  const heading = $derived(tbl !== "" ? m.dbColumns() : sch !== "" ? m.dbTables() : m.dbSchemas());
  /** The database's own estimate for the open table. */
  const counted = $derived(
    tbl !== "" && table.data?.estimated_rows != null
      ? { rows: table.data.estimated_rows, at: table.data.last_analyzed_at }
      : undefined,
  );

  const refresh = createMutation(() => ({
    mutationFn: async () =>
      body(await api.POST("/api/v1/w/{ws}/catalogs/{cat}:refresh", { params: { path: { ws, cat } } })),
    onSuccess: () => client.invalidateQueries({ queryKey: keys.foreign(ws, cat) }),
  }));
</script>

{#if catalog.isPending}
  <Loading />
{:else if catalog.isError}
  <ErrorState read error={catalog.error} onRetry={() => catalog.refetch()} />
{:else if !external}
  <Empty title={m.dbNotExternal()} body={m.dbNothingBody()} icon="db" />
{:else}
  {#snippet connectionLink()}
    {#if catalog.data?.connection}
      <a
        href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: catalog.data.connection })}
      >
        {m.dbConnection()}
      </a>
    {/if}
  {/snippet}
  {@const facts = [
    ...(catalog.data.connection ? [{ label: m.connectPick(), value: connectionLink }] : []),
    ...(counted ? [{ label: m.dbRowsLabel(), value: about(counted.rows) }] : []),
    ...(counted ? [{ label: m.dbCounted(), value: counted.at ? at(counted.at) : m.dbNotCounted() }] : []),
  ]}
  {#if facts.length > 0}<Facts items={facts} />{/if}
  <div class="row">
    <h2>{heading}</h2>
    <span class="spacer"></span>
    <button class="k-btn k-btn--sm" type="button" disabled={refresh.isPending} onclick={() => refresh.mutate()}>
      {m.dbRefresh()}
    </button>
  </div>
  <p role="status" class="muted">
    {#if refresh.data}
      {refresh.data.refreshed
        ? m.dbRefreshed({ when: at(refresh.data.refreshed_at) })
        : m.dbRefreshedRecently({ when: at(refresh.data.refreshed_at) })}
    {/if}
  </p>
  {#if refresh.isError}<ErrorState error={refresh.error} title={m.dbRefreshFailed()} />{/if}
  {#if shown.isPending}
    <Loading />
  {:else if shown.isError && !pagingFailed && needsCompute(shown.error)}
    <Empty title={m.dbNoCompute({ name: parts[0] ?? "" })} body={m.dbNoComputeBody()} icon="cpu">
      {#snippet actions()}
        <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/computes", { ws })}>{m.dbComputes()}</a>
        <button class="k-btn" type="button" onclick={() => shown.refetch()}>{m.dbRetry()}</button>
      {/snippet}
    </Empty>
  {:else if shown.isError && !pagingFailed}
    <ErrorState read error={shown.error} onRetry={() => shown.refetch()} />
  {:else if tbl !== "" && table.data}
    {@const t = table.data}
    {#if t.comment}<p>{t.comment}</p>{/if}
    {#if t.estimated_rows != null && !t.last_analyzed_at}<p class="muted">{m.dbNeverAnalyzed()}</p>{/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.dbColumns()}>
      <table class="k-grid k-grid--rows">
        <thead>
          <tr>
            <th scope="col">{m.dbColumn()}</th>
            <th scope="col">{m.dbType()}</th>
            <th scope="col">{m.dbNull()}</th>
            <th scope="col">{m.dbComment()}</th>
          </tr>
        </thead>
        <tbody>
          {#each t.columns as c (c.name)}
            <tr>
              <td class="lead">{c.name}</td>
              <td data-label={m.dbType()}>{c.type}</td>
              <td data-label={m.dbNull()}>{c.nullable === undefined ? "" : c.nullable ? m.checkYes() : m.checkNo()}</td>
              <td data-label={m.dbComment()}>{c.comment ?? ""}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else if children.length === 0 && !list.hasNextPage}
    <Empty title={m.dbNothing()} body={m.dbNothingBody()} icon="db" />
  {:else}
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--rows" aria-label={heading}>
        <thead>
          <tr>
            <th scope="col">{m.dbName()}</th>
            {#if sch !== ""}<th scope="col">{m.dbRowsLabel()}</th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each children as c (c.id)}
            <tr>
              <td class="lead">
                <a href={resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path: pathOf(c.name) })}>
                  {c.name}
                </a>
                {#if c.kind && c.kind !== "table"}<span class="k-badge">{c.kind}</span>{/if}
                {#if c.has_primary_key === false && c.kind === "table"}<span class="k-badge">{m.dbNoKey()}</span>{/if}
              </td>
              {#if sch !== ""}
                <td data-label={m.dbRowsLabel()}>{c.estimated_rows == null ? "" : about(c.estimated_rows)}</td>
              {/if}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More {list} label={m.dbMore()} />
  {/if}
{/if}
