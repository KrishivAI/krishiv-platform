<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Updates tab of a materialized view or a streaming table: how it stands, the button that updates it, and its
     last updates with how and why each was done. An answer that could not be read again is not shown as the state of
     now. Its own chunk. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ago } from "#lib/ago.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/datasetupdates.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { pipelinesKey, runPipeline } from "#lib/pipelines/queries.ts";
  import { methodText, whyText } from "#lib/pipelines/refresh-text.ts";
  import { runStateText } from "#lib/pipelines/runs-text.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import {
    canUpdate,
    readsOf,
    stateText,
    updatesQuery,
    usageQuery,
    workedMs,
    type DatasetBlock,
    type DatasetUpdate,
  } from "./datasets.ts";
  import { datasetKey, stateQuery } from "./queries.ts";

  let { ws, name }: { ws: string; name: string } = $props();

  const IDLE_POLL_MS = 60_000;
  const gone = (error: unknown) => error instanceof ApiError && error.status === 404;

  const client = useQueryClient();
  const standing = createQuery(() => ({
    ...stateQuery(ws, name),
    retry: false,
    refetchInterval: (q: { state: { data?: { refreshing: boolean } | undefined } }) =>
      q.state.data?.refreshing ? LIVE_POLL_MS : IDLE_POLL_MS,
  }));
  const s = $derived(standing.data);
  const busy = $derived(s?.refreshing ?? false);
  const words = $derived(s && stateText(s.state));
  const list = createInfiniteQuery(() => ({
    ...updatesQuery(ws, name),
    retry: false,
    refetchInterval: busy ? LIVE_POLL_MS : (false as const),
  }));
  const updates = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const longest = $derived(Math.max(1, ...updates.map((u) => workedMs(u) ?? 0)));
  // Only for those who manage it: to anybody else the server answers that there is none.
  const usage = createQuery(() => ({ ...usageQuery(ws, name), retry: false }));
  const reads = $derived(readsOf(usage.data));

  let now = $state.raw(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), IDLE_POLL_MS);
    return () => clearInterval(tick);
  });
  // The end of an update comes with the state, when the list is no longer read again. One that failed again between
  // two answers changes only when it was seen.
  let seen: string | undefined;
  let stale = $state(false);
  $effect(() => {
    const at = s && `${s.refreshing} ${s.last_refresh_at} ${s.state} ${s.seen_at}`;
    if (seen !== undefined && at !== undefined && at !== seen) stale = true;
    seen = at ?? seen;
  });
  // After what is being read, never in its place: that would throw away the page "Show older updates" asked for.
  $effect(() => {
    if (!stale || list.isFetching) return;
    stale = false;
    void list.refetch({ cancelRefetch: false });
  });
  const older = {
    get error() {
      return list.error;
    },
    get hasNextPage() {
      return list.hasNextPage;
    },
    get isFetchingNextPage() {
      return list.isFetchingNextPage;
    },
    get isFetchNextPageError() {
      return list.isFetchNextPageError;
    },
    fetchNextPage() {
      // The next page takes the place of a read of them all, which is then still to be done.
      if (list.isFetching) stale = true;
      return list.fetchNextPage();
    },
  };

  const key = retryKey();
  const update = createMutation(() => ({
    mutationFn: (of: { ws: string; pipeline: string; dataset: string; name: string }) =>
      runPipeline(of.ws, of.pipeline, { datasets: [of.dataset] }, key.headers(of)),
    onSuccess: () => key.done(),
    onSettled: (_run: unknown, _error: unknown, of: { ws: string; pipeline: string; dataset: string; name: string }) =>
      Promise.all([
        client.invalidateQueries({ queryKey: datasetKey(of.ws, of.name) }),
        client.invalidateQueries({ queryKey: pipelinesKey(of.ws) }),
      ]),
  }));

  // The form is loaded when first opened, for the page's size budget.
  const form = () => import("./ReleaseBlock.svelte");
  let releasing = $state.raw<DatasetBlock | undefined>();

  /** What was done, how long it took and why. An update that did not complete says that first. */
  function lineOf(u: DatasetUpdate): string {
    const ms = workedMs(u);
    return [
      u.state === "completed" && u.method ? undefined : runStateText(u.state),
      u.method && methodText(u.method),
      ms !== undefined && durationText(ms, locale()),
      u.error_class ?? whyText(u),
    ]
      .filter(Boolean)
      .join(" · ");
  }
</script>

{#snippet pipelineLink()}
  {#if s?.pipeline}
    <a href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: s.pipeline.id })}>{s.pipeline.name}</a>
  {/if}
{/snippet}

<div class="stack">
  {#if standing.isPending}
    <Loading />
  {:else if standing.isError && gone(standing.error)}
    <Empty title={m.noPipeline()} heading={2} />
  {:else if standing.isError || !s || !words}
    <ErrorState error={standing.error} heading={2} onRetry={() => void standing.refetch()} />
  {:else}
    {@const pipeline = s.pipeline}
    <div class="row">
      <p class="row" role="status">
        <span class={badgeClass(words.tone)}>{words.text}</span>
        {#if s.refreshing && s.state !== "refreshing"}<span class={badgeClass("info")}>{m.refreshing()}</span>{/if}
        {#if words.note}<span class="help">{words.note}</span>{/if}
      </p>
      {#if pipeline && canUpdate(s)}
        <span class="spacer"></span>
        <button
          type="button"
          class="k-btn"
          disabled={s.refreshing || update.isPending}
          onclick={() => update.mutate({ ws, pipeline: pipeline.id, dataset: pipeline.dataset, name })}
        >
          {m.updateNow()}
        </button>
      {/if}
    </div>
    {#if update.isError}<ErrorState error={update.error} title={m.updateFailed()} heading={2} />{/if}
    <div>
      <Facts
        items={[
          { label: m.lastUpdate(), value: s.last_refresh_at ? ago(s.last_refresh_at, locale(), now) : m.never() },
          ...(s.last_method ? [{ label: m.method(), value: methodText(s.last_method) }] : []),
          ...(pipeline ? [{ label: m.pipeline(), value: pipelineLink }] : []),
          ...(s.seen_at ? [{ label: m.checked(), value: ago(s.seen_at, locale(), now) }] : []),
          ...(reads
            ? [
                {
                  label: m.queries(),
                  value: new Intl.NumberFormat(locale()).format(reads.reads),
                  ...(reads.known < 30 && { help: m.queriesHelp({ known: reads.known }) }),
                },
              ]
            : []),
        ]}
      />
    </div>

    {#if s.blocks.length > 0}
      <div class="k-part">
        <h2 id="u-blocks">{m.blocks()}</h2>
        <ul class="k-list k-list--facts" aria-labelledby="u-blocks">
          {#each s.blocks as block, i (i)}
            {#snippet act()}
              {#if block.may_release}
                <button
                  type="button"
                  class="k-btn"
                  aria-label={m.releaseNamed({ source: block.source_name ?? "" })}
                  onclick={() => (releasing = block)}
                >
                  {m.release()}
                </button>
              {/if}
            {/snippet}
            <ListRow
              icon="shield"
              tone="warn"
              name={block.source_name ?? m.hiddenSource()}
              line={m.blockedSince({ when: startedText(block.since, now, locale()) })}
              end={act}
            />
          {/each}
        </ul>
      </div>
      {#if releasing}
        {@const block = releasing}
        <Lazy load={form}>
          {#snippet children(ReleaseBlock)}
            <ReleaseBlock {ws} {name} dataset={s.dataset_id} {block} onclose={() => (releasing = undefined)} />
          {/snippet}
        </Lazy>
      {/if}
    {/if}

    <div class="k-part">
      <h2 id="u-history">{m.history()}</h2>
      {#if list.isError && !list.isFetchNextPageError}
        {#if gone(list.error)}
          <p class="help">{m.needsRead()}</p>
        {:else}
          <ErrorState error={list.error} onRetry={() => void list.refetch()} />
        {/if}
      {:else if list.isPending}
        <Loading />
      {:else if updates.length === 0}
        <Empty title={m.none()} />
      {:else}
        <ul class="k-list k-list--facts" aria-labelledby="u-history">
          {#each updates as u (u.id)}
            {@const ms = workedMs(u)}
            <ListRow
              icon={u.state === "failed" ? "err" : "refresh"}
              {...u.state === "failed" ? { tone: "err" } : {}}
              name={startedText(u.committed_at ?? u.started_at ?? u.queued_at, now, locale())}
              href={pipeline &&
                resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline: pipeline.id, run: u.id })}
              line={lineOf(u)}
            >
              <!-- The row's words say the same: how it was done and how long that took. -->
              {#if ms !== undefined}
                <svg
                  width="120"
                  height="8"
                  class={["u-bar hide-phone", u.method?.toLowerCase() === "incremental" && "part"]}
                  aria-hidden="true"
                >
                  <rect width="{Math.max(2, (100 * ms) / longest)}%" height="100%" rx="2" />
                </svg>
              {/if}
            </ListRow>
          {/each}
        </ul>
        <More list={older} label={m.older()} />
      {/if}
    </div>
  {/if}
</div>

<style>
  .u-bar {
    fill: var(--muted);
  }
  .part {
    fill: var(--accent);
  }
</style>
