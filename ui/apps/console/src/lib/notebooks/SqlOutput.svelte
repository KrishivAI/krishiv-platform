<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A SQL cell's output: this page's run (its state, a failure, the first rows), or the result an earlier visit
     stored. Both are one table of text. `note` says why a shown result is not the stored one. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { monthText } from "#lib/month.ts";
  import { cellValue } from "#lib/notebooks/render.ts";
  import { SHOWN_ROWS, type SqlRun } from "#lib/notebooks/sqlcell.ts";
  import { totalOf, type StoredSql, type StoreNote } from "#lib/notebooks/sqlstore.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let {
    ws,
    run,
    stored,
    label,
    earlier = false,
    note,
    sessionState = false,
  }: {
    ws: string;
    /** This page's run; it goes before `stored`. */
    run?: SqlRun;
    stored?: StoredSql;
    label: string;
    /** The output ran another version of the cell's source. */
    earlier?: boolean;
    note?: StoreNote | "not-kept";
    /** The run set something that ended with its statement. */
    sessionState?: boolean;
  } = $props();

  const n = (v: number) => v.toLocaleString(locale());

  const status = $derived.by(() => {
    if (note === "not-kept") return undefined;
    if (run) {
      const s = run.statement;
      if (!s) return run.error === undefined ? m.submitting() : m.failed();
      if (s.state === "pending") return m.queued({ compute: s.compute });
      if (s.state === "running") return s.stage ?? m.running();
      if (s.state === "succeeded") return m.succeeded({ time: durationText(s.elapsed_ms ?? 0, locale()) });
      if (s.stopped_by_budget) {
        const { name, month } = s.stopped_by_budget;
        return m.stoppedByBudget({ name, month: monthText(month, locale()) });
      }
      return s.state === "cancelled" ? m.cancelled() : m.failed();
    }
    if (stored?.cancelled) return m.cancelled();
    return stored?.error ? m.failed() : m.cellDone();
  });
  const message = $derived(run ? run.statement?.error?.message : stored?.error?.message);
  const failed = $derived(
    run ? run.statement?.state === "failed" || run.error !== undefined : stored?.error !== undefined,
  );

  const table = $derived.by(() => {
    if (run) {
      if (!run.page) return undefined;
      const rows = run.page.rows.slice(0, SHOWN_ROWS).map((r) => r.map(cellValue));
      const total = totalOf(run);
      return {
        columns: run.page.columns.map((c) => c.name),
        rows,
        total: total ?? rows.length,
        partial: total === undefined,
      };
    }
    return stored?.table && { ...stored.table, partial: stored.partial };
  });
</script>

<div class="nb-out" class:is-earlier={earlier} aria-live="polite">
  {#if status}
    <p class="nb-status" class:is-err={failed}>
      {status}{#if message}: {message}{/if}
      {#if run?.statement?.query_id}
        <a
          class="nb-profile"
          href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: run.statement.query_id })}
          title={m.profileTitle()}
        >
          {m.profile()}
        </a>
      {/if}
    </p>
  {/if}
  {#if earlier}<p class="nb-quiet nb-earlier">{m.earlierVersion()}</p>{/if}
  {#if note === "not-kept"}
    <p class="nb-quiet">{m.sqlNotKept()}</p>
  {:else if note}
    <p class="nb-quiet nb-notstored">{note === "another-run" ? m.sqlAnotherRun() : m.sqlNotStored()}</p>
  {/if}
  {#if sessionState}<p class="nb-quiet">{m.sqlNoCarry()}</p>{/if}
  {#if !run && stored?.tooLarge}<p class="k-callout k-callout--warn nb-lost">{m.outputTooLarge()}</p>{/if}
  {#if note !== "not-kept" && run?.error !== undefined && run.statement?.state !== "failed"}
    <ErrorState error={run.error} />
  {/if}
  {#if table}
    {#if table.rows.length === 0}
      <p class="nb-quiet">{m.noRows()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap nb-grid" tabindex="0" role="region" aria-label={label}>
        <table class="k-grid">
          <thead>
            <tr>
              {#each table.columns as col, ci (ci)}<th scope="col">{col}</th>{/each}
            </tr>
          </thead>
          <tbody>
            {#each table.rows as row, ri (ri)}
              <tr>
                {#each row as v, ci (ci)}<td class:nb-null={v === null}>{v ?? m.nullValue()}</td>{/each}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if table.partial}
        <p class="nb-quiet">{m.rowsFirst({ shown: n(table.rows.length) })}</p>
      {:else if table.total > table.rows.length}
        <p class="nb-quiet">{m.rowsShown({ shown: n(table.rows.length), total: n(table.total) })}</p>
      {/if}
    {/if}
  {/if}
</div>
