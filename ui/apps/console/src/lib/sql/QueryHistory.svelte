<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "History", at the right: the queries this person ran in the last week, newest first. A row shows the query's result
     while it is kept; when it is not, the row offers the text, which opens as a new file (the record's text is masked,
     so it is never run from here). Loaded when it is first opened. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { durationText } from "#lib/format.ts";
  import * as s from "#lib/i18n/gen/sql-save.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { stateView, type QueryRecord } from "#lib/queries/model.ts";
  import { listText } from "#lib/queries/words.ts";
  import { meQuery } from "#lib/session.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { recentQuery } from "./last.ts";
  import { statementQuery } from "./queries.ts";

  let {
    ws,
    busy,
    onshow,
    ontext,
    onclose,
  }: {
    ws: string;
    /** A query runs now: its result keeps the panel. */
    busy: boolean;
    onshow: (statement: string, record: QueryRecord) => void;
    ontext: (record: QueryRecord) => Promise<void>;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  const recent = createQuery(() => recentQuery(ws, me.data?.id));

  // The statement is read before the panel turns to it: it may have expired since the list was read.
  const show = createMutation(() => ({
    mutationFn: async (q: QueryRecord) => {
      const w = ws;
      const read = await client.fetchQuery(statementQuery(w, q.statement_id ?? undefined));
      return { w, id: read.id };
    },
    onSuccess: ({ w, id }: { w: string; id: string }, q: QueryRecord) => {
      if (w === ws) onshow(id, q);
    },
  }));
  const text = createMutation(() => ({ mutationFn: (q: QueryRecord) => ontext(q) }));

  let chosen = $state<string>();
  function choose(q: QueryRecord): void {
    chosen = q.query_id;
    text.reset();
    show.reset();
    if (q.statement_id) show.mutate(q);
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

<aside class="sqlx-hist" aria-label={s.history()}>
  <div class="sqlx-side-h">
    <h2>{s.history()}</h2>
    <button
      type="button"
      class="k-btn k-btn--sm k-btn--icon k-btn--ghost"
      aria-label={s.closeHistory()}
      onclick={onclose}
      {@attach (b: HTMLButtonElement) => b.focus()}
    >
      <Icon name="x" small />
    </button>
  </div>
  {#if recent.isError || me.isError}
    <p class="sqlx-qs-n">
      <span role="alert">{s.historyFailed()}</span>
      <button type="button" class="k-btn k-btn--sm" onclick={() => void recent.refetch()}>{s.queriesRetry()}</button>
    </p>
  {:else if recent.data?.length === 0}
    <p class="sqlx-qs-n">{s.historyNone()}</p>
  {/if}
  <ul>
    {#each recent.data ?? [] as q (q.query_id)}
      <li>
        <button type="button" class="sqlx-hist-i" disabled={busy || show.isPending} onclick={() => choose(q)}>
          <code>{listText(q.statement_text ?? "")}</code>
          <span>{when(q)}</span>
        </button>
        {#if chosen === q.query_id && (!q.statement_id || show.isError)}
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
</aside>
