<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Plan tab of a finished run: the query record's plan nodes (GetQuery shape, section 2.7). Its code and the
     record are loaded when the tab opens, never for a run nobody looks at the plan of. The cache holds the served
     record itself, as the Query page reads it under the same key; this read only views it. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { detailOf, readRecord, type QueryRecord } from "#lib/queries/record.ts";
  import { keys } from "#lib/query.ts";
  import SqlError from "./SqlError.svelte";
  import { isTerminal, type Statement } from "./model.ts";
  import { planLines } from "./plan.ts";

  let { ws, statement }: { ws: string; statement: Statement } = $props();

  // The record gets its plan when the statement ends; read before that it would stay without one.
  const ended = $derived(isTerminal(statement.state));
  const record = createQuery(() => ({
    queryKey: keys.query(ws, statement.query_id ?? ""),
    queryFn: () => readRecord(ws, statement.query_id ?? ""),
    select: (r: QueryRecord) => detailOf(r),
    enabled: ended && !!statement.query_id,
    refetchOnWindowFocus: false,
    retry: false,
  }));
  const plan = $derived(record.data?.plan ? planLines(record.data.plan) : []);
</script>

{#if !ended}
  <p class="sqlx-note" role="status">{m.planPending()}</p>
{:else if !statement.query_id}
  <p class="sqlx-note">{m.planNoQuery()}</p>
{:else if record.error}
  <SqlError what={m.planFailed()} error={record.error} onRetry={() => void record.refetch()} />
{:else if !record.data}
  <p class="sqlx-note" role="status">{m.planLoading()}</p>
{:else if record.data.plan_pending}
  <p class="sqlx-note" role="status">{m.planPending()}</p>
{:else if plan.length === 0}
  <p class="sqlx-note">{m.planNone()}</p>
{:else}
  <ul class="sqlx-plan" aria-label={m.planLabel()}>
    {#each plan as p, i (i)}
      <li class="sqlx-plan-d{Math.min(p.depth, 12)}">
        {p.name}{#if p.repeat}<span class="muted"> {m.planRepeat()}</span>{/if}
      </li>
    {/each}
  </ul>
{/if}
