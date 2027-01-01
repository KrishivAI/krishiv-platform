<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One query, by the key of its row: its text, who ran it, how long and on what. While it runs it is read again every
     few seconds. Only the person's own statement can be stopped here. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { forget } from "#lib/forget.ts";
  import { capital, dataBytes } from "#lib/format.ts";
  import { title } from "#lib/i18n/gen/activity.ts";
  import * as m from "#lib/i18n/gen/activity-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText, longText } from "#lib/jobs/when.ts";
  import { cancelQuery, encodePath, openMasked } from "#lib/queries/again.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import { stateView, summaryOf } from "#lib/queries/model.ts";
  import { detailOf, ranInSearch, ranOn, type QueryRecord } from "#lib/queries/record.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Details from "#lib/frame/RowDetails.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { keyParts, ownVisit, readOne } from "./one-query.ts";
  import { queryWho } from "./rows.ts";
  import { sqlParts } from "./sql-parts.ts";

  let { ws, id, phone, list, close }: { ws: string; id: string; phone: boolean; list: string; close: () => void } =
    $props();

  const client = useQueryClient();
  const goesOn = (s: string | undefined) => s === "queued" || s === "running";
  /** An address may have the engine's id only, which another query can get later: from the first read on, this one is read
   *  by its own key, and nothing of it is kept for the next visit, which asks for the id anew. */
  let ownKey: string | undefined;
  const one = $derived.by(() => {
    const exact = keyParts(id) !== undefined;
    const queryKey = [...keys.queryAll(ws), "row", id, ...(exact ? [] : ownVisit())] as const;
    const queryFn = async () => {
      const read = await readOne(ws, ownKey ?? id);
      ownKey = read.id;
      return read;
    };
    return { queryKey, queryFn, ...(!exact && { gcTime: 0 }) };
  });
  const record = createQuery(() => ({
    ...one,
    refetchInterval: (q: { state: { data?: QueryRecord } }) => (goesOn(q.state.data?.state) ? LIVE_POLL_MS : false),
    retry: false,
  }));
  const computes = createQuery(() => computesQuery(ws));
  const me = createQuery(() => meQuery());
  // It may be read no longer: then its text, read before, is not shown either.
  const gone = $derived(record.error instanceof ApiError && record.error.status === 404);
  $effect(() => {
    if (gone) forget(client, one.queryKey);
  });
  const r = $derived(gone ? undefined : record.data);
  const live = $derived(goesOn(r?.state));
  const q = $derived(r ? detailOf(r, ranOn(computes.data?.items ?? [], r)?.name) : undefined);

  const statement = $derived(r ? summaryOf(r, me.data?.id, () => undefined).cancel_by : null);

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
      out.push([m.at(), capital(atText(q.started_at ?? q.submitted_at, now, locale()), locale()) || undefined]);
      out.push([m.took(), q.wall_ms === null ? undefined : longText(q.wall_ms, locale())]);
      out.push([m.read(), read], [m.ranOn(), q.compute]);
    }
    return out.filter((f): f is [string, string] => !!f[1]);
  });

  const stop = createMutation(() => ({
    mutationFn: (own: string) => cancelQuery(ws, own),
    onSettled: async () => {
      await client.invalidateQueries({ queryKey: keys.queryAll(ws) });
    },
  }));
  const again = createMutation(() => ({
    // Read anew: the person may have lost the right to read it since the panel was opened, and its text with it.
    mutationFn: async ({ read, w }: { read: typeof one; w: string }) =>
      openMasked(w, (await client.fetchQuery({ ...read, staleTime: 0 })).statement_text),
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
  }));
</script>

{#snippet actions()}
  {#if statement}
    {@const own = statement}
    <button class="k-btn" type="button" disabled={stop.isPending} onclick={() => stop.mutate(own)}>
      {m.stop()}
    </button>
  {/if}
  {#if q?.text}
    <button class="k-btn" type="button" disabled={again.isPending} onclick={() => again.mutate({ read: one, w: ws })}>
      {m.openInSql()}
    </button>
  {/if}
{/snippet}

<Details back={title()} label={m.query()} {phone} {list} {close} actions={q?.text || statement ? actions : undefined}>
  {#if q}
    {#if q.text_hidden || !q.text}
      <p class="muted">{q.text_hidden ? m.textHidden() : m.noText()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre
        class="ac-sql"
        tabindex="0"
        role="region"
        aria-label={m.query()}>{#each sqlParts(q.text) as p, i (i)}{#if p.kind}<span class="ac-{p.kind}">{p.text}</span
            >{:else}{p.text}{/if}{/each}</pre>
    {/if}
    <dl class="rd-set">
      {#each facts as [label, value] (label)}<div>
          <dt>{label}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
    {#if q.reported}<p class="muted">{m.reported()}</p>{/if}
    {#if q.error}
      <div class="k-error" role="note">
        <Icon name="err" />
        <h3>{m.queryFailed()}</h3>
        <p>{q.error.message || q.error.error_class}</p>
      </div>
    {/if}
    {#if stop.isError}<ErrorState error={stop.error} title={m.stopFailed()} />{/if}
    {#if stop.data === false}<p role="status">{m.stopLate()}</p>{/if}
    {#if again.isError}<ErrorState error={again.error} title={m.openFailed()} />{/if}
    <p>
      <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved path with a query string -->
      <a
        href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q.id }) +
          ranInSearch({ compute: r?.compute_id, session: q.session })}
      >
        {m.allDetails()}
      </a>
      <!-- eslint-enable svelte/no-navigation-without-resolve -->
    </p>
  {:else if gone}
    <Empty title={m.gone()} body={m.goneBody()} />
  {:else if record.isError}
    <ErrorState read error={record.error} onRetry={() => void record.refetch()} />
  {:else}
    <Loading lines={4} />
  {/if}
</Details>
