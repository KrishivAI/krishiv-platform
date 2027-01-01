<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One table of the Data page: beside the list, or on a phone a page of its own. What the server does not say, or the
     person may not read, is left out. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { readsQuery } from "#lib/access/manages.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { addressOf } from "#lib/catalog/address.ts";
  import { kindWord } from "#lib/catalog/kinds.ts";
  import { qualified } from "#lib/catalog/names.ts";
  import { nameParts } from "#lib/catalog/objects.ts";
  import { objectQuery, ownerQuery } from "#lib/catalog/queries.ts";
  import { USED_BY_SERVED } from "#lib/catalog/served.ts";
  import { statsQuery } from "#lib/catalog/tablestats.ts";
  import { forget } from "#lib/forget.ts";
  import RowDetails from "#lib/frame/RowDetails.svelte";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { capital } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/data-table.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { nodeKey, usedByQuery } from "#lib/lineage/lineage.ts";
  import { encodePath, openText } from "#lib/queries/again.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { dataPage } from "./opened.svelte.ts";
  import { amountText, namesText, readers, stateOf, updatedText } from "./tables.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const table = createQuery(() => ({ ...objectQuery(ws, id), retry: false }));
  // It may be read no longer: then what was read before is not shown either.
  const gone = $derived(table.error instanceof ApiError && [400, 404].includes(table.error.status));
  const client = useQueryClient();
  $effect(() => {
    if (gone) forget(client, objectQuery(ws, id).queryKey);
  });
  const o = $derived(gone ? undefined : table.data);
  const names = $derived(o ? nameParts(o.full_name) : []);
  $effect(() => {
    dataPage.opened = o ? names : undefined;
    return () => (dataPage.opened = undefined);
  });

  const stats = createInfiniteQuery(() => ({ ...statsQuery(ws, id), enabled: o?.kind === "table", retry: false }));
  const usedBy = createInfiniteQuery(() => ({
    ...usedByQuery(ws, o ? nodeKey(o) : ""),
    enabled: USED_BY_SERVED && o !== undefined,
    retry: false,
  }));
  const grants = createQuery(() => ({ ...ownerQuery(ws, o), retry: false }));

  const facts = $derived.by(() => {
    if (!o) return [];
    const now = stateOf(stats.data?.pages[0]?.items ?? []);
    const when = now.at === undefined ? "" : updatedText(now.at, Date.now(), locale());
    // Nobody named is not "nobody uses it": the server knows only what it has read.
    const uses = (usedBy.data?.pages ?? []).flatMap((p) => p.items).flatMap((u) => (u.name ? [u.name] : []));
    const rows: [string, string][] = [];
    if (o.kind !== "table") rows.push([m.factKind(), kindWord(o.kind)]);
    if (o.comment) rows.push([m.factAbout(), o.comment]);
    if (now.rows !== undefined) rows.push([m.factRows(), amountText(now.rows, locale())]);
    if (when) rows.push([m.factUpdated(), capital(when, locale())]);
    if (uses.length > 0) rows.push([m.factUsedBy(), namesText(uses, 5, usedBy.hasNextPage)]);
    if (grants.data) rows.push([m.factCanRead(), namesText(readers(grants.data))]);
    return rows;
  });

  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const asksSql = $derived(
    o !== undefined && o.kind !== "metric_view" && names.length === 3 && (caps.data?.menu.includes("sql") ?? false),
  );
  const reads = createQuery(() => ({ ...readsQuery(ws, o && asksSql ? `${o.kind}/${o.id}` : ""), retry: false }));
  // Only a clear no hides Query: when the question itself fails, the SQL page says what is wrong.
  const mayQuery = $derived(asksSql && !reads.isPending && reads.data !== false);
  const query = createMutation(() => ({
    mutationFn: (of: { ws: string; names: readonly string[] }) =>
      openText(of.ws, `SELECT * FROM ${qualified(...of.names)} LIMIT 100;\n`),
    onSuccess: async (path: string, of) => {
      if (of.ws === ws) await goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) }));
    },
  }));
</script>

{#snippet actions()}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf writes a resolved address -->
  <a class="k-btn" href={addressOf(ws, ...names)}>{m.open()}</a>
  {#if mayQuery}
    <button class="k-btn" type="button" disabled={query.isPending} onclick={() => query.mutate({ ws, names })}>
      {m.query()}
    </button>
  {/if}
{/snippet}

<RowDetails
  label={o?.name ?? m.table()}
  {phone}
  {list}
  back={menuLabel("data")}
  {close}
  actions={o ? actions : undefined}
>
  {#if o}
    {#if query.isError}<ErrorState error={query.error} title={m.queryFailed()} />{/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if o.columns && o.columns.length > 0}
      <h3 id="dt-columns">{m.columns()}</h3>
      <table class="columns" aria-labelledby="dt-columns">
        <thead><tr><th scope="col">{m.columnName()}</th><th scope="col">{m.columnType()}</th></tr></thead>
        <tbody>
          {#each o.columns as c (c.name)}<tr><td>{c.name}</td><td>{c.type}</td></tr>{/each}
        </tbody>
      </table>
    {/if}
  {:else if gone}
    <Empty title={m.gone()} body={m.goneBody()} />
  {:else if table.isError}
    <ErrorState read error={table.error} onRetry={() => table.refetch()} />
  {:else}
    <Loading />
  {/if}
</RowDetails>

<style>
  h3 {
    margin: var(--space-6) 0 var(--space-1);
  }
  .columns {
    width: 100%;
    border-collapse: collapse;
  }
  .columns th {
    color: var(--text-2);
    font-weight: 400;
  }
  .columns th,
  .columns td {
    padding: var(--space-2) var(--space-3) var(--space-2) 0;
    border-bottom: 1px solid var(--border);
    text-align: start;
    overflow-wrap: anywhere;
  }
  .columns td {
    font: var(--t-data);
  }
</style>
