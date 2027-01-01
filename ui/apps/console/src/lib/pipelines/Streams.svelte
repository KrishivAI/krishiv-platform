<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The tables a pipeline reads live: how far each is, which one makes the source keep its log, and those it no longer
     reads. `?stream=` opens one of them. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/pipelines-streams.ts";
  import * as pages from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { joined } from "#lib/settings/joined.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import {
    holdsTheLog,
    roughTime,
    streamHref,
    streamsQuery,
    streamStateText,
    streamStateTone,
    type Stream,
  } from "./streams.ts";

  let { ws, pipeline }: { ws: string; pipeline: string } = $props();

  const read = createInfiniteQuery(() => streamsQuery(ws, pipeline));
  const gone = createInfiniteQuery(() => streamsQuery(ws, pipeline, true));
  const rows = $derived(read.data?.pages.flatMap((p) => p.items) ?? []);
  const past = $derived(gone.data?.pages.flatMap((p) => p.items) ?? []);
  const holder = $derived(holdsTheLog(rows));

  const number = (n: number) => new Intl.NumberFormat(locale()).format(n);
  function line(s: Stream): string {
    const copying = s.state === "snapshotting" || s.state === "resyncing";
    return joined([
      m.into({ table: s.target_table }),
      copying
        ? typeof s.rows_total === "number"
          ? m.copiedOf({ rows: number(s.rows_copied), total: number(s.rows_total) })
          : m.copied({ rows: number(s.rows_copied) })
        : "",
      !copying && s.state !== "removed" && typeof s.lag_seconds === "number"
        ? m.behind({ time: roughTime(s.lag_seconds, locale()) })
        : "",
      !copying && s.last_commit_at ? m.lastChange({ time: startedText(s.last_commit_at, Date.now(), locale()) }) : "",
    ]);
  }
  const tone = (s: Stream) => {
    const t = streamStateTone(s.state);
    return t === "err" || t === "warn" ? t : undefined;
  };
</script>

{#snippet list(label: string, streams: readonly Stream[])}
  <ul class="k-list k-list--facts" aria-label={label}>
    {#each streams as s (s.id)}
      {@const wrong = tone(s)}
      <ListRow
        icon={wrong ?? "table"}
        {...wrong ? { tone: wrong } : {}}
        name={s.source_object}
        href={streamHref(page.url, s.id)}
        line={line(s)}
      >
        {#snippet end()}<span class={badgeClass(streamStateTone(s.state))}>{streamStateText(s.state)}</span>{/snippet}
      </ListRow>
    {/each}
  </ul>
{/snippet}

<div class="st-parts">
  {#if read.isPending}
    <Loading lines={4} />
  {:else if read.isError && !read.isFetchNextPageError && rows.length === 0}
    <ErrorState read error={read.error} onRetry={() => void read.refetch()} />
  {:else}
    {#if holder}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <div>
          <strong>{m.holdsTitle({ table: holder.source_object })}</strong>
          <p>
            {m.holdsBody({ bytes: dataBytes(holder.lag_bytes ?? 0, locale()) })}
            {#if holder.position}{m.holdsAt({ position: holder.position })}{/if}
          </p>
        </div>
      </div>
    {/if}
    {#if rows.length > 0}
      {@render list(m.listLabel(), rows)}
    {:else if !read.hasNextPage}
      <Empty title={m.noneTitle()} body={m.noneBody()} icon="table" heading={2} />
    {/if}
    <More list={read} label={pages.loadMore()} />
  {/if}
  {#if past.length > 0}
    <section class="st-part">
      <h2>{m.removedTitle()}</h2>
      {@render list(m.removedTitle(), past)}
      <More list={gone} label={pages.loadMore()} />
    </section>
  {/if}
</div>

<style>
  /* A gap, not margins: the lists set their own margin to 0. */
  .st-parts,
  .st-part {
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
  }
  .st-part {
    gap: var(--space-2);
    margin-top: var(--space-4);
  }
</style>
