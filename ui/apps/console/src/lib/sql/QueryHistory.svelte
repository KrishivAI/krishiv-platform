<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What stands under "History": the queries this person ran in the last week, newest first. A row shows the query's result
     while it is kept; when it is not, the row offers the text, which goes into the new query (the record's text is masked,
     so it is never run from here). Loaded when it is first opened. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { durationText } from "#lib/format.ts";
  import * as s from "#lib/i18n/gen/sql-save.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { stateView, type QueryRecord } from "#lib/queries/model.ts";
  import { listText } from "#lib/queries/words.ts";
  import { meQuery } from "#lib/session.ts";
  import { recentQuery } from "./last.ts";
  import { statementQuery } from "./queries.ts";

  let {
    ws,
    busy,
    turn,
    onshow,
    onopentext,
  }: {
    ws: string;
    /** A query runs now: its result keeps the panel. */
    busy: boolean;
    /** Counts what the panel turned to: an answer that comes after the next turn is not shown. */
    turn: () => number;
    onshow: (statement: string, record: QueryRecord) => void;
    onopentext: (record: QueryRecord) => Promise<void>;
  } = $props();

  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  const recent = createInfiniteQuery(() => recentQuery(ws, me.data?.id));

  let list = $state<HTMLElement>();
  async function more(): Promise<void> {
    if (recent.isFetchingNextPage) return;
    const pressed = document.activeElement;
    const read = await recent.fetchNextPage();
    // The button goes with the last page, and must not take the focus along; a focus that moved on stays there.
    const now = document.activeElement;
    if (!read.hasNextPage && (now === pressed || now === document.body)) list?.focus();
  }

  // The statement is read before the panel turns to it: it may have expired since the list was read.
  type Asked = { q: QueryRecord; w: string; at: number };
  const show = createMutation(() => ({
    mutationFn: async ({ q, w }: Asked) => {
      const read = await client.fetchQuery(statementQuery(w, q.statement_id ?? undefined));
      return read.id;
    },
    onSuccess: (id: string, { q, w, at }: Asked) => {
      if (w === ws && at === turn()) onshow(id, q);
    },
  }));
  const text = createMutation(() => ({ mutationFn: (q: QueryRecord) => onopentext(q) }));

  let chosen = $state<string>();
  function choose(q: QueryRecord): void {
    chosen = q.id;
    text.reset();
    show.reset();
    if (q.statement_id) show.mutate({ q, w: ws, at: turn() });
  }
  const gone = (q: QueryRecord) =>
    !q.statement_id || (show.error instanceof ApiError && (show.error.status === 404 || show.error.status === 410));

  const when = (q: QueryRecord) => {
    const parts = [q.submitted_at ? startedText(q.submitted_at, Date.now(), locale()) : ""];
    if (q.state !== "finished") parts.push(stateView(q.state).word);
    else if (q.wall_ns != null) parts.push(durationText(q.wall_ns / 1e6, locale()));
    return parts.filter(Boolean).join(", ");
  };
</script>

<div class="sqlx-hist" tabindex="-1" bind:this={list} {@attach (el: HTMLElement) => el.focus()}>
  {#if (me.isError && !me.data) || (recent.isError && !recent.isFetchNextPageError)}
    <p class="sqlx-qs-n">
      <span role="alert">{s.historyFailed()}</span>
      <button type="button" class="k-btn k-btn--sm" onclick={() => void (me.data ? recent : me).refetch()}>
        {s.queriesRetry()}
      </button>
    </p>
  {:else if recent.data?.length === 0 && !recent.hasNextPage}
    <p class="sqlx-qs-n">{s.historyNone()}</p>
  {/if}
  <ul>
    {#each recent.data ?? [] as q (q.id)}
      <li>
        <button type="button" class="sqlx-hist-i" disabled={busy || show.isPending} onclick={() => choose(q)}>
          <code>{listText(q.statement_text ?? "")}</code>
          <span>{when(q)}</span>
        </button>
        {#if chosen === q.id && (!q.statement_id || show.isError)}
          <p class="sqlx-qs-n">
            <span role="alert">{gone(q) ? m.lastGone() : m.lastShowFailed()}</span>
            <button type="button" class="k-btn k-btn--sm" onclick={() => text.mutate(q)} disabled={text.isPending}>
              {m.lastText()}
            </button>
            {#if text.isError}<span role="alert">{m.lastTextFailed()}</span>{/if}
          </p>
        {/if}
      </li>
    {/each}
  </ul>
  {#if recent.hasNextPage}
    <p class="sqlx-qs-n">
      {#if recent.isFetchNextPageError}<span role="alert">{s.historyFailed()}</span>{/if}
      <button type="button" class="k-btn k-btn--sm" onclick={() => void more()}>
        {s.historyMore()}
      </button>
    </p>
  {/if}
</div>
