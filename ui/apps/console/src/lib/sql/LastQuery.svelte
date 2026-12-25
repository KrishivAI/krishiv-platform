<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- LastQuery: under the empty result panel of an editor that has run nothing yet, the person's last query of this
     workspace: its state, its first line, and its result while the statement is kept. Its text opens as a new file,
     as from the Queries page (the record's text is masked, so it is never run from here). Nothing shows without one,
     or when the history cannot be read. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { stateView, type QueryRecord } from "#lib/queries/model.ts";
  import { startedText } from "#lib/queries/time.ts";
  import { listText } from "#lib/queries/words.ts";
  import { meQuery } from "#lib/session.ts";
  import { lastQuery } from "./last.ts";
  import { statementQuery } from "./queries.ts";

  let {
    ws,
    onShow,
    onText,
  }: {
    ws: string;
    /** Shows the statement's result in the panel. */
    onShow: (statement: string, record: QueryRecord) => void;
    /** Opens the record's text in the editor. */
    onText: (record: QueryRecord) => Promise<void>;
  } = $props();

  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  const last = createQuery(() => lastQuery(ws, me.data?.id, true));
  const r = $derived(last.data ?? undefined);
  const state = $derived(r ? stateView(r.state) : undefined);

  // The statement is read before the panel turns to it: it may have expired since the list was read.
  const show = createMutation(() => ({
    mutationFn: async (q: QueryRecord) => {
      const w = ws;
      const s = await client.fetchQuery(statementQuery(w, q.statement_id ?? undefined));
      return { w, id: s.id, q };
    },
    onSuccess: ({ w, id, q }: { w: string; id: string; q: QueryRecord }) => {
      if (w === ws) onShow(id, q);
    },
  }));
  const text = createMutation(() => ({ mutationFn: (q: QueryRecord) => onText(q) }));
  // What an earlier query's buttons answered says nothing of another query or workspace.
  const shown = $derived(`${ws} ${r?.query_id ?? ""}`);
  $effect(() => {
    void shown;
    untrack(() => {
      show.reset();
      text.reset();
    });
  });
  const gone = $derived(show.error instanceof ApiError && show.error.status === 404);
</script>

{#if r && state && r.statement_text}
  <section class="sqlx-last" aria-labelledby="sqlx-last-t">
    <h3 id="sqlx-last-t">{m.lastTitle()}</h3>
    <p class="sqlx-last-s">
      <span class={badgeClass(state.tone)}>{state.word}</span>
      {#if r.submitted_at}<span>{m.lastStarted({ time: startedText(r.submitted_at, Date.now(), locale()) })}</span>{/if}
    </p>
    <code>{listText(r.statement_text)}</code>
    {#if gone || !r.statement_id}
      <p role={gone ? "alert" : undefined}>{m.lastGone()}</p>
    {:else if show.error}
      <p role="alert">{m.lastShowFailed()}</p>
    {/if}
    {#if text.error}<p role="alert">{m.lastTextFailed()}</p>{/if}
    <div class="acts">
      {#if r.statement_id && !gone}
        <button class="k-btn" onclick={() => show.mutate(r)} disabled={show.isPending}>{m.lastShow()}</button>
      {/if}
      <button class="k-btn" onclick={() => text.mutate(r)} disabled={text.isPending}>{m.lastText()}</button>
    </div>
  </section>
{/if}
