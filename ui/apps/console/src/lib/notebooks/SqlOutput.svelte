<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A SQL cell's output: this page's run (a failure, the first rows), or the result an earlier visit stored, as a table
     or as the chart the cell keeps in its metadata. How the run goes stands in the cell's own line. `note` says why a
     shown result is not the stored one. -->
<script lang="ts">
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { monthText } from "#lib/month.ts";
  import CellTable from "#lib/notebooks/CellTable.svelte";
  import { cellValue } from "#lib/notebooks/render.ts";
  import { SHOWN_ROWS, type SqlRun } from "#lib/notebooks/sqlcell.ts";
  import { totalOf, type StoredSql, type StoreNote } from "#lib/notebooks/sqlstore.ts";
  import type { Picked } from "#lib/sql/chart.ts";
  import { errorPosition, failureBody } from "#lib/sql/model.ts";
  import SqlError from "#lib/sql/SqlError.svelte";
  import Lazy from "#lib/states/Lazy.svelte";

  let {
    run,
    source = "",
    stored,
    label,
    earlier = false,
    note,
    sessionState = false,
    chart,
    onpick,
  }: {
    /** This page's run; it goes before `stored`. */
    run?: SqlRun;
    /** The text `run` sent: the engine's place is in it. */
    source?: string | undefined;
    stored?: StoredSql;
    label: string;
    /** The output ran another version of the cell's source. */
    earlier?: boolean;
    note?: StoreNote | "not-kept";
    /** The run set something that ended with its statement. */
    sessionState?: boolean;
    /** The columns of the cell's chart; without it the rows are a table. */
    chart?: Picked | undefined;
    onpick?: (p: Picked) => void;
  } = $props();

  const n = (v: number) => v.toLocaleString(locale());

  const budget = $derived.by(() => {
    const by = run?.statement?.stopped_by_budget;
    return by && m.stoppedByBudget({ name: by.name, month: monthText(by.month, locale()) });
  });
  const failure = $derived.by(() => {
    if (note === "not-kept" || budget) return undefined;
    const said = run?.statement?.error;
    if (run?.statement?.state === "failed") return new ApiError(400, said && failureBody(said));
    if (run) return run.error;
    const e = stored?.error;
    return e && new ApiError(400, { class: e.name, code: "statement_failed", message: e.message, support_id: "" });
  });

  const line = $derived(errorPosition(run?.statement, source)?.line);

  const table = $derived.by(() => {
    if (run) {
      if (!run.page) return undefined;
      const rows = run.page.rows.slice(0, SHOWN_ROWS).map((r) => r.map(cellValue));
      const total = totalOf(run);
      return {
        columns: run.page.columns.map((c) => c.name),
        types: run.page.columns.map((c) => c.type),
        rows,
        total: total ?? rows.length,
        partial: total === undefined,
      };
    }
    return stored?.table && { ...stored.table, partial: stored.partial };
  });
  const chartRows = $derived(
    table && {
      columns: table.columns.map((name, i) => ({ name, type: table.types[i] ?? "", nullable: true })),
      rows: table.rows,
      more: table.partial || table.total > table.rows.length,
    },
  );
  const shown = $derived(
    earlier || note || budget || sessionState || failure !== undefined || table || (!run && stored?.tooLarge),
  );
</script>

{#if shown}
  <div class="nb-out" class:is-earlier={earlier}>
    {#if budget}<p class="nb-lost">{budget}</p>{/if}
    {#if earlier}<p class="nb-quiet nb-earlier">{m.earlierVersion()}</p>{/if}
    {#if note === "not-kept"}
      <p class="nb-quiet">{m.sqlNotKept()}</p>
    {:else if note}
      <p class="nb-quiet nb-notstored">{note === "another-run" ? m.sqlAnotherRun() : m.sqlNotStored()}</p>
    {/if}
    {#if sessionState}<p class="nb-quiet">{m.sqlNoCarry()}</p>{/if}
    {#if !run && stored?.tooLarge}<p class="nb-lost">{m.outputTooLarge()}</p>{/if}
    {#if failure !== undefined}<SqlError error={failure} {line} heading={2} />{/if}
    {#if table && chartRows}
      {#if table.rows.length === 0}
        <p class="nb-quiet">{m.noRows()}</p>
      {:else if chart}
        <div role="region" aria-label={label}>
          <Lazy load={() => import("#lib/notebooks/CellChart.svelte")}>
            {#snippet children(CellChart)}
              <CellChart rows={chartRows} picked={chart} onpick={(p) => onpick?.(p)} />
            {/snippet}
          </Lazy>
        </div>
      {:else}
        <CellTable columns={table.columns} types={table.types} rows={table.rows} {label} />
        {#if table.partial}
          <p class="nb-quiet">{m.rowsFirst({ shown: n(table.rows.length) })}</p>
        {:else if table.total > table.rows.length}
          <p class="nb-quiet">{m.rowsShown({ shown: n(table.rows.length), total: n(table.total) })}</p>
        {/if}
      {/if}
    {/if}
  </div>
{/if}
