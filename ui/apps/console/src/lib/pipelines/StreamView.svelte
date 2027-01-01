<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One table that a pipeline reads live: how far it is, what stopped it and what happened to it, with its two dangerous
     ends: copying it again and no longer reading it. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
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
  import Facts from "#lib/ui/Facts.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { principalText } from "./people.ts";
  import { pipelinesKey } from "./queries.ts";
  import {
    copiesAgain,
    eventText,
    isOrphaned,
    roughTime,
    streamErrorText,
    streamEventsQuery,
    streamNote,
    streamQuery,
    streamStateText,
    streamStateTone,
    type Stream,
  } from "./streams.ts";

  let {
    ws,
    pipeline,
    id,
    me,
    editable,
    back,
  }: {
    ws: string;
    pipeline: string;
    id: string;
    me: string | undefined;
    /** The pipeline is neither deleted nor a project's. */
    editable: boolean;
    /** The address of the list. */
    back: string;
  } = $props();

  const client = useQueryClient();
  const stream = createQuery(() => streamQuery(ws, pipeline, id));
  const events = createInfiniteQuery(() => streamEventsQuery(ws, pipeline, id));
  const s = $derived(stream.data);
  const happened = $derived(events.data?.pages.flatMap((p) => p.items) ?? []);
  const missing = $derived(
    (s !== undefined && s.pipeline_id !== pipeline) ||
      (stream.error instanceof ApiError && stream.error.status === 404),
  );
  const reread = () => client.invalidateQueries({ queryKey: [...pipelinesKey(ws), pipeline] });

  // The stream is read again by itself; another state means that its history has grown.
  let before: string | undefined;
  $effect(() => {
    const now = s?.state;
    untrack(() => {
      if (before !== undefined && now !== undefined && now !== before) void events.refetch();
      before = now ?? before;
    });
  });

  let doing = $state<"resync" | "detach">();
  const time = (at: string) => startedText(at, Date.now(), locale());
  const number = (n: number) => new Intl.NumberFormat(locale()).format(n);
  function lag(of: Stream): string | undefined {
    const late = typeof of.lag_seconds === "number" ? roughTime(of.lag_seconds, locale()) : undefined;
    const bytes = typeof of.lag_bytes === "number" ? dataBytes(of.lag_bytes, locale()) : undefined;
    return late !== undefined && bytes !== undefined ? m.lagBoth({ time: late, bytes }) : (late ?? bytes);
  }
  const facts = (of: Stream) => {
    const late = of.state === "removed" ? undefined : lag(of);
    return [
      { label: m.factInto(), value: of.target_table },
      { label: m.factLastChange(), value: of.last_commit_at ? time(of.last_commit_at) : m.never() },
      ...(late === undefined ? [] : [{ label: m.factLag(), value: late, help: m.factLagHelp() }]),
      ...(of.mode === "changes"
        ? []
        : [
            {
              label: m.factRows(),
              value:
                typeof of.rows_total === "number"
                  ? m.rowsOf({ rows: number(of.rows_copied), total: number(of.rows_total) })
                  : number(of.rows_copied),
            },
          ]),
    ];
  };
</script>

<div class="sv-parts">
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page with its tab's list -->
  <p><a href={back}>{m.back()}</a></p>
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="table" heading={2} />
  {:else if stream.isError && !s}
    <ErrorState error={stream.error} onRetry={() => void stream.refetch()} />
  {:else if !s}
    <Loading lines={4} />
  {:else}
    {@const note = streamNote(s)}
    {@const wrong = s.last_error}
    <div class="sv-head">
      <h2>{s.source_object}</h2>
      <span class={badgeClass(streamStateTone(s.state))}>{streamStateText(s.state)}</span>
    </div>
    {#if wrong}
      <div class={["k-callout", s.state === "failed" ? "k-callout--err" : "k-callout--warn"]} role="status">
        <Icon name={s.state === "failed" ? "err" : "warn"} />
        <div>
          <strong>{s.state === "failed" ? m.errorTitle() : m.troubleTitle()}</strong>
          <p>
            {streamErrorText(wrong.class)}
            {#if isOrphaned(s)}
              <a
                href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: s.connection_id })}
              >
                {m.connection()}
              </a>
            {/if}
          </p>
          <p class="sv-class">
            <code>{wrong.class}</code>
            {joined([
              wrong.sqlstate ? m.sqlstate({ code: wrong.sqlstate }) : "",
              wrong.constraint ? m.constraint({ name: wrong.constraint }) : "",
            ])}
          </p>
        </div>
      </div>
    {/if}
    {#if note}<p>{note}</p>{/if}
    <Facts items={facts(s)} />
    {#if s.position}<p class="sv-position">{m.position({ position: s.position })}</p>{/if}
    {#if editable && s.state !== "removed"}
      {#if s.mode === "changes"}<p>{m.cannotReplay()}</p>{/if}
      <div class="sv-ends">
        {#if copiesAgain(s)}
          <button class="k-btn" type="button" onclick={() => (doing = "resync")}>{m.resync()}</button>
        {/if}
        <button class="k-btn" type="button" onclick={() => (doing = "detach")}>{m.detach()}</button>
      </div>
    {/if}

    <section class="sv-part">
      <h2>{m.historyTitle()}</h2>
      {#if events.isPending}
        <Loading lines={3} />
      {:else if events.isError && !events.isFetchNextPageError && happened.length === 0}
        <ErrorState read error={events.error} onRetry={() => void events.refetch()} />
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.historyTitle()}>
          <table class="k-grid k-grid--rows">
            <thead>
              <tr><th>{m.colWhen()}</th><th>{m.colWhat()}</th><th>{m.colWho()}</th><th>{m.colRun()}</th></tr>
            </thead>
            <tbody>
              {#each happened as e (e.seq)}
                <tr>
                  <td><time datetime={e.at}>{time(e.at)}</time></td>
                  <td>{eventText(e)}</td>
                  <td>{e.actor ? principalText(e.actor, me) : m.system()}</td>
                  <td>
                    {#if e.update_id}
                      <a
                        href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", {
                          ws,
                          pipeline,
                          run: e.update_id,
                        })}
                      >
                        {m.openRun()}
                      </a>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        <More list={events} label={pages.loadMore()} />
      {/if}
    </section>

    {#if doing === "resync"}
      {#await import("./ResyncStream.svelte") then { default: ResyncStream }}
        <ResyncStream {ws} stream={s} onchanged={reread} onclosed={() => (doing = undefined)} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {:else if doing === "detach"}
      {#await import("./DetachStream.svelte") then { default: DetachStream }}
        <DetachStream {ws} stream={s} onchanged={reread} onclosed={() => (doing = undefined)} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
  {/if}
</div>

<style>
  /* A gap, not margins: the facts set their own margin to 0. */
  .sv-parts,
  .sv-part {
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
  }
  .sv-part {
    gap: var(--space-2);
    margin-top: var(--space-4);
  }
  .sv-head,
  .sv-ends {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .sv-head > h2,
  .sv-class,
  .sv-position {
    overflow-wrap: anywhere;
  }
  .sv-class,
  .sv-position {
    color: var(--muted);
  }
</style>
