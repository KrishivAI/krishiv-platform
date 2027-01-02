<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The page of a copy of a pipeline, made to test a change: while it is made, how it differs from the live one, and
     when it ends. `?making=` is the operation that builds it, `?table=` opens one table that differs. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, type Snippet, untrack } from "svelte";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { addressName } from "#lib/catalog/address.ts";
  import { nameParts } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/pipelines-copy.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as t from "#lib/i18n/gen/pipelines-page.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import { type Operation, operationQuery } from "#lib/sample.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import SupportId from "#lib/states/SupportId.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import {
    atLimit,
    backUntil,
    type Copy,
    copyBody,
    copyPipeline,
    copyTitle,
    diffLine,
    diffQuery,
    endedUnused,
    extendCopy,
    onDay,
    percentText,
    readsChanged,
    rowsText,
    schemasOf,
    stageOf,
  } from "./copies.ts";
  import CopyTable from "./CopyTable.svelte";
  import { type Pipeline, problemsOf } from "./model.ts";
  import { graphQuery, keepPipeline, pipelineQuery, pipelinesKey, runQuery } from "./queries.ts";
  import { firstFailed, going, type PipelineRun } from "./runs.ts";

  let {
    ws,
    pipeline: p,
    copy,
    me,
    deployed,
    editable,
    runs,
    now,
    busy,
    badge,
    actions,
    said,
    onrun,
    onrestore,
  }: {
    ws: string;
    pipeline: Pipeline;
    copy: Copy;
    me: string | undefined;
    deployed: boolean;
    editable: boolean;
    /** Its updates, newest first. */
    runs: readonly PipelineRun[];
    now: number;
    /** Something the page's buttons sent has no answer yet. */
    busy: boolean;
    badge: Snippet;
    actions: Snippet;
    /** What the page's buttons led to. */
    said: Snippet;
    onrun: () => void;
    onrestore: () => void;
  } = $props();

  const client = useQueryClient();
  const loc = $derived(locale());
  const mine = $derived(p.owner.id === me);
  const path = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: p.id }));
  const editor = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: p.id }));

  const source = createQuery(() => pipelineQuery(ws, copy.of));
  const from = $derived(source.data);
  const title = $derived(copyTitle(p, from?.name));
  const back = $derived(
    from
      ? { href: resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: from.id }), label: from.name }
      : { href: resolve("/(app)/w/[ws]/pipelines", { ws }), label: l.title() },
  );

  const asked = $derived(page.url.searchParams.get("making"));
  const operation = createQuery(() => operationQuery(ws, asked ? ({ id: asked } as Operation) : undefined));
  const building = $derived(asked && operation.data?.target?.id === p.id ? operation.data : undefined);
  const stage = $derived(stageOf(deployed, runs, building));

  // Only one update read alone names its tables.
  const last = $derived(runs[0]);
  const run = createQuery(() => ({
    ...runQuery(ws, p.id, last?.id ?? ""),
    enabled: last !== undefined && (stage === "making" || last.state === "failed"),
    refetchInterval: (q: { state: { data?: PipelineRun } }) => (going(q.state.data) ? LIVE_POLL_MS : (false as const)),
  }));
  const names = $derived(run.data?.refreshes?.map((r) => r.name) ?? []);
  const broke = $derived(last?.state === "failed" && !going(last) ? last : undefined);
  const brokeTable = $derived(broke ? firstFailed(run.data?.refreshes ?? [])?.name : undefined);

  // Its end changes what the server says about the copy: whether it is live, its last update and how it differs.
  const underway = $derived(going(last) || building?.state === "pending" || building?.state === "running");
  let was = false;
  $effect(() => {
    if (was && !underway) untrack(() => void client.invalidateQueries({ queryKey: pipelinesKey(ws) }));
    was = underway;
  });

  const diff = createQuery(() => ({ ...diffQuery(ws, p.id), enabled: stage === "built" && !p.deleted_at }));
  const graph = createQuery(() => ({ ...graphQuery(ws, p.id), enabled: deployed }));
  const schemas = $derived(graph.data ? schemasOf(graph.data) : []);
  const part = $derived(copy.sampled?.percent);

  const name = $derived(page.url.searchParams.get("table"));
  const table = $derived(name === null ? undefined : diff.data?.datasets.find((d) => d.name === name));
  const query = $derived(table?.copy === undefined ? undefined : addressName(nameParts(table.copy)));

  const day = (iso: string | undefined | null) => onDay(iso, now, loc);
  const limit = $derived(atLimit(p, copy));
  const until = $derived(p.deleted_at ? backUntil(p.deleted_at, now) : undefined);
  const lead = $derived.by(() => {
    if (p.deleted_at)
      return endedUnused(p, copy) ? m.leadEnded({ day: day(p.deleted_at) }) : m.leadDeleted({ day: day(p.deleted_at) });
    if (stage === "making") return undefined;
    return limit ? m.leadLimit({ day: day(copy.expires_at) }) : m.leadEnds({ day: day(copy.expires_at) });
  });

  let gone = false;
  onDestroy(() => (gone = true));
  const keepKey = retryKey();
  const keep = createMutation(() => ({
    mutationFn: (sent: { ws: string; id: string }) => extendCopy(sent.ws, sent.id, keepKey.headers(sent)),
    onSuccess: (now: Pipeline, sent: { ws: string; id: string }) => {
      keepKey.done();
      keepPipeline(client, sent.ws, now);
    },
    onSettled: (_: Pipeline | undefined, __: Error | null, sent: { ws: string; id: string }) =>
      client.invalidateQueries({ queryKey: pipelinesKey(sent.ws) }),
  }));

  // The server starts a build that failed again, with the tables that were chosen for it.
  const againKey = retryKey();
  const again = createMutation(() => ({
    mutationFn: (sent: { ws: string; of: string }) =>
      copyPipeline(sent.ws, sent.of, copyBody("changed", [], undefined), againKey.headers(sent)),
    onSuccess: async (made: { copy: string; building: string | undefined }, sent: { ws: string; of: string }) => {
      againKey.done();
      void client.invalidateQueries({ queryKey: pipelinesKey(sent.ws) });
      if (gone) return;
      const to = resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws: sent.ws, pipeline: made.copy });
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above
      await goto(made.building ? `${to}?making=${encodeURIComponent(made.building)}` : to, { replaceState: true });
    },
  }));
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- resolved above -->
{#snippet broken(what: string, message: string | undefined, problems: readonly string[], support?: string)}
  <section class="k-error" aria-labelledby="pc-broke">
    <Icon name="err" />
    <h2 id="pc-broke" class="jb-broke">{what}</h2>
    {#if message}<p class="jb-broke">{message}</p>{/if}
    {#each problems as problem, i (i)}<p class="jb-broke">{problem}</p>{/each}
    <p>{m.notMadeNote()}</p>
    <div class="acts">
      <a class="k-btn" href={editor}>{m.openFiles()}</a>
      {#if deployed && editable}
        <button class="k-btn" disabled={busy} onclick={onrun}>{m.again()}</button>
      {:else if !deployed && mine}
        <!-- It is asked for as the person's own copy, so another person's cannot be made again from here. -->
        <button class="k-btn" disabled={again.isPending} onclick={() => again.mutate({ ws, of: copy.of })}>
          {m.again()}
        </button>
      {/if}
    </div>
    {#if support}<SupportId id={support} />{/if}
  </section>
{/snippet}

{#snippet queryIt()}
  <a
    class="k-btn"
    href="{resolve('/(app)/w/[ws]/sql/[...file]', { ws, file: '' })}?from={encodeURIComponent(query ?? '')}"
  >
    {mine ? m.query() : m.queryThe()}
  </a>
{/snippet}

{#snippet facts()}
  <section class="jb-part" aria-labelledby="pc-copy">
    <div class="k-part-head">
      <h2 id="pc-copy">{mine ? m.yours() : m.theCopy()}</h2>
      {#if editable && !limit && !keep.isSuccess}
        <button class="k-btn k-btn--ghost" disabled={keep.isPending} onclick={() => keep.mutate({ ws, id: p.id })}>
          {m.keep()}
        </button>
      {/if}
    </div>
    <div role="status">
      {#if keep.isSuccess}<p class="jb-said">{m.kept({ day: day(copy.expires_at) })}</p>{/if}
    </div>
    {#if keep.isError}<ErrorState error={keep.error} title={m.keepFailed()} />{/if}
    <dl class="jb-set">
      {#if schemas.length > 0}
        <div>
          <dt>{m.writesTo()}</dt>
          {#each schemas as schema (schema)}<dd>{schema}</dd>{/each}
        </div>
      {/if}
      <div>
        <dt>{m.reads()}</dt>
        <dd>
          {part != null
            ? m.readsPart({ percent: percentText(part, loc) })
            : copy.sampled
              ? m.readsSome()
              : m.readsLive()}
        </dd>
      </div>
      <div>
        <dt>{m.updates()}</dt>
        <dd>{mine ? m.updatesByYou() : m.updatesByHand()}</dd>
      </div>
      <div>
        <dt>{m.lastUpdate()}</dt>
        <dd>{deployed ? atText(copy.last_update_at, now, loc) : m.lastUpdateNone()}</dd>
      </div>
      <div>
        <dt>{m.endsOn()}</dt>
        <dd>{day(copy.expires_at)}</dd>
      </div>
    </dl>
    {#if from}<p class="jb-quiet">{m.putLive()} <a href={back.href}>{from.name}</a>.</p>{/if}
  </section>
{/snippet}

{#if name !== null && !p.deleted_at}
  <PageHead
    title={name}
    back={{ href: path, label: mine ? m.yours() : m.theCopy() }}
    lead={table ? m.tableLead() : undefined}
    actions={query === undefined ? undefined : queryIt}
    bar
  />
  {#if diff.isError && !diff.data}
    <ErrorState error={diff.error} title={m.differsFailed()} onRetry={() => void diff.refetch()} />
  {:else if table}
    <p>{diffLine(table, readsChanged(table, diff.data?.datasets ?? [], graph.data))}</p>
    {#if diff.data?.sampled}<p class="help">{m.sampledAny()}</p>{/if}
    <CopyTable {table} {mine} />
  {:else if diff.isLoading}
    <Loading lines={4} />
  {:else}
    <Empty title={m.tableGone()} body={m.tableNoneBody()} heading={2}>
      {#snippet actions()}<a class="k-btn" href={path}>{mine ? m.openYours() : m.theCopy()}</a>{/snippet}
    </Empty>
  {/if}
{:else}
  <PageHead {title} {back} {lead} {badge} actions={stage === "making" || p.deleted_at ? undefined : actions} bar />
  {@render said()}
  {#if p.deleted_at}
    <Empty title={m.ended()} body={until ? m.backUntil({ day: day(until) }) : m.backOver()} icon="hist" heading={2}>
      {#snippet actions()}
        {#if until}
          <button class="k-btn k-btn--primary" disabled={busy} onclick={onrestore}>{m.bringBack()}</button>
        {/if}
      {/snippet}
    </Empty>
  {:else if stage === "making"}
    <section class="jb-part" aria-labelledby="pc-making">
      <h2 id="pc-making">{mine ? m.making() : m.makingThe()}</h2>
      <progress class="k-bar" aria-labelledby="pc-making"></progress>
      <p role="status">
        {names.length === 0
          ? m.makingAny()
          : names.length === 1
            ? m.makingOne({ name: names[0] ?? "" })
            : m.makingMany({ count: names.length })}
      </p>
    </section>
  {:else}
    {#if stage === "broken"}
      {#if deployed}
        {@render broken(
          brokeTable ? m.notBuilt({ name: brokeTable }) : mine ? m.notMade() : m.notMadeThe(),
          broke?.error_message ?? undefined,
          [],
        )}
      {:else}
        {@render broken(
          mine ? m.notMade() : m.notMadeThe(),
          building?.error?.message,
          problemsOf(building?.error?.details).map((x) => x.message),
          building?.error?.support_id,
        )}
      {/if}
      {#if again.isError}<ErrorState error={again.error} title={m.againFailed()} />{/if}
    {:else if stage === "fresh"}
      <Empty title={m.freshTitle()} body={m.freshBody()} icon="file" heading={2} />
    {:else}
      {#if broke}
        <section class="k-error" aria-labelledby="pc-update">
          <Icon name="err" />
          <h2 id="pc-update" class="jb-broke">{brokeTable ? t.brokeTable({ name: brokeTable }) : t.broke()}</h2>
          {#if broke.error_message}<p class="jb-broke">{broke.error_message}</p>{/if}
          <div class="acts">
            <a
              class="k-btn"
              href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline: p.id, run: broke.id })}
            >
              {t.seeUpdate()}
            </a>
          </div>
        </section>
      {/if}
      <section class="jb-part" aria-labelledby="pc-differs">
        <h2 id="pc-differs">{m.differs()}</h2>
        {#if diff.isError}
          <ErrorState error={diff.error} title={m.differsFailed()} onRetry={() => void diff.refetch()} />
        {:else if !diff.data}
          <Loading lines={3} />
        {/if}
        {#if diff.data}
          {@const datasets = diff.data.datasets}
          {#if diff.data.production_moved}
            <div class="k-callout k-callout--warn">
              <b>{m.moved()}</b>
              <p>{m.movedNote()}</p>
            </div>
          {/if}
          {#if datasets.length === 0}
            <p>{m.same()}</p>
          {:else}
            <ul class="k-list" aria-labelledby="pc-differs">
              {#each datasets as d (d.name)}
                <ListRow
                  icon="table"
                  name={d.name}
                  href="{path}?table={encodeURIComponent(d.name)}"
                  line={diffLine(d, readsChanged(d, datasets, graph.data))}
                  end={rowsText(d)}
                />
              {/each}
            </ul>
          {/if}
          <p class="jb-quiet">
            {#if diff.data.sampled}
              {diff.data.sampled.percent != null
                ? m.sampled({ percent: percentText(diff.data.sampled.percent, loc) })
                : m.sampledAny()}
            {/if}
            {m.unreadable()}
          </p>
        {/if}
      </section>
    {/if}
    {@render facts()}
  {/if}
{/if}
