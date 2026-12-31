<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One query: its text, who ran it, how long and on what. While it runs it is read again every few seconds. Only a
     query of the person's own editor has a statement that can be stopped here. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { dataBytes } from "#lib/format.ts";
  import { title } from "#lib/i18n/gen/activity.ts";
  import * as m from "#lib/i18n/gen/activity-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText, longText } from "#lib/jobs/when.ts";
  import { cancelQuery, encodePath, openAgain } from "#lib/queries/again.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import { stateView } from "#lib/queries/model.ts";
  import { detailOf, ranOn, readRecord, type QueryRecord } from "#lib/queries/record.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Details from "#lib/frame/RowDetails.svelte";
  import { queryWho } from "./rows.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const client = useQueryClient();
  const goesOn = (s: string | undefined) => s === "queued" || s === "running";
  const record = createQuery(() => ({
    queryKey: keys.query(ws, id),
    queryFn: () => readRecord(ws, id),
    refetchInterval: (q: { state: { data?: QueryRecord } }) => (goesOn(q.state.data?.state) ? LIVE_POLL_MS : false),
    retry: false,
  }));
  const computes = createQuery(() => computesQuery(ws));
  const me = createQuery(() => meQuery());
  const r = $derived(record.data);
  const live = $derived(goesOn(r?.state));
  const q = $derived(r ? detailOf(r, ranOn(computes.data?.items ?? [], r)?.name) : undefined);

  let now = $state(Date.now());
  $effect(() => {
    if (!live) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  const facts = $derived.by(() => {
    if (!q || !r) return [];
    const began = Date.parse(q.started_at ?? q.submitted_at ?? "");
    const mine = r.principal_id !== undefined && r.principal_id === me.data?.id;
    const who = queryWho({ source: q.source, source_name: q.source_name, person: q.person ?? "", mine });
    const read = q.bytes_read === null ? undefined : dataBytes(q.bytes_read, locale());
    const out: [string, string | undefined][] = [[m.who(), who]];
    if (live) {
      const time = Number.isFinite(began) ? longText(Math.max(0, now - began), locale()) : undefined;
      out.push([q.state === "queued" ? m.waitingFor() : m.runningFor(), time]);
      out.push([m.readSoFar(), read], [m.runsOn(), q.compute]);
    } else {
      out.push([m.state(), stateView(q.state).word]);
      out.push([m.at(), atText(q.started_at ?? q.submitted_at, now, locale()) || undefined]);
      out.push([m.took(), q.wall_ms === null ? undefined : longText(q.wall_ms, locale())]);
      out.push([m.read(), read], [m.ranOn(), q.compute]);
    }
    return out.filter((f): f is [string, string] => !!f[1]);
  });

  const stop = createMutation(() => ({
    mutationFn: (statement: string) => cancelQuery(ws, statement),
    onSettled: async () => {
      await client.invalidateQueries({ queryKey: keys.query(ws, id) });
      await client.invalidateQueries({ queryKey: keys.queryAll(ws) });
    },
  }));
  const again = createMutation(() => ({
    mutationFn: () => openAgain(ws, { id }),
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
  }));
  const gone = $derived(record.error instanceof ApiError && record.error.status === 404);
</script>

{#snippet actions()}
  {#if live && r?.statement_id}
    {@const statement = r.statement_id}
    <button class="k-btn" type="button" disabled={stop.isPending} onclick={() => stop.mutate(statement)}>
      {m.stop()}
    </button>
  {/if}
  {#if q?.text}
    <button
      class={["k-btn", phone && "k-btn--primary"]}
      type="button"
      disabled={again.isPending}
      onclick={() => again.mutate()}
    >
      {m.openInSql()}
    </button>
  {/if}
{/snippet}

<Details
  back={title()}
  label={m.query()}
  {phone}
  {list}
  {close}
  actions={q?.text || (live && r?.statement_id) ? actions : undefined}
>
  {#if q}
    {#if q.text_hidden || !q.text}
      <p class="muted">{q.text_hidden ? m.textHidden() : m.noText()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="ac-sql" tabindex="0" role="region" aria-label={m.query()}>{q.text}</pre>
    {/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if q.error}
      <div class="k-error" role="note">
        <h3>{m.queryFailed()}</h3>
        <p>{q.error.message || q.error.error_class}</p>
      </div>
    {/if}
    {#if stop.isError}<ErrorState error={stop.error} title={m.stopFailed()} />{/if}
    {#if stop.data === false}<p role="status">{m.stopLate()}</p>{/if}
    {#if again.isError}<ErrorState error={again.error} title={m.openFailed()} />{/if}
    <p><a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id })}>{m.allDetails()}</a></p>
  {:else if gone}
    <Empty title={m.gone()} body={m.goneBody()} />
  {:else if record.isError}
    <ErrorState read error={record.error} onRetry={() => void record.refetch()} />
  {:else}
    <Loading lines={4} />
  {/if}
</Details>
