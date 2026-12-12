<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The result grid (UI17): TanStack Virtual over rows and columns with the gallery's `k-grid`
     markup, so 100,000 rows of a wide result keep a few dozen cells in the page. Sizes and offsets are written
     through the CSSOM (cssom.ts), which the page's `style-src 'self'` allows. The row and column counts are in
     `aria-rowcount` / `aria-colcount`, each shown row and cell carries its index, so a screen reader knows where it
     is in rows that are not in the page. `onVisible` gets the last shown row, for reading the next page. -->
<script lang="ts">
  import { createVirtualizer } from "@tanstack/svelte-virtual";
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { px } from "./cssom.ts";
  import { cellText, columnWidth, isNumeric, type Cell, type ResultColumn } from "./model.ts";

  let {
    columns,
    rows,
    label,
    onVisible,
    rowCount,
  }: {
    columns: ResultColumn[];
    rows: Cell[][];
    label: string;
    onVisible?: (lastRow: number) => void;
    /** Rows in the whole result while more pages are still to read: the statement's count, or -1 when unknown. */
    rowCount?: number;
  } = $props();

  const ROW_H = 33; // --row-h-compact plus the bottom border, fixed by .sqlx-grid td
  const RN_W = 64;

  let scroller = $state<HTMLDivElement>();
  const widths = $derived(columns.map(columnWidth));

  const rowV = createVirtualizer<HTMLDivElement, HTMLTableRowElement>({
    count: 0,
    getScrollElement: () => scroller ?? null,
    estimateSize: () => ROW_H,
    overscan: 12,
  });
  const colV = createVirtualizer<HTMLDivElement, HTMLTableCellElement>({
    count: 0,
    horizontal: true,
    getScrollElement: () => scroller ?? null,
    estimateSize: (i) => widths[i] ?? 120,
    overscan: 3,
  });

  // `setOptions` publishes the store again, so it runs untracked: the effects follow the rows, the widths and the
  // scroll element only (read inside, it would run itself again without end).
  $effect(() => {
    const count = rows.length;
    const el = scroller;
    untrack(() => $rowV.setOptions({ count, getScrollElement: () => el ?? null }));
  });
  $effect(() => {
    const w = widths;
    const el = scroller;
    untrack(() => {
      $colV.setOptions({ count: w.length, getScrollElement: () => el ?? null, estimateSize: (i) => w[i] ?? 120 });
      $colV.measure();
    });
  });

  const vRows = $derived($rowV.getVirtualItems());
  const vCols = $derived($colV.getVirtualItems());
  const padTop = $derived(vRows[0]?.start ?? 0);
  const padBottom = $derived($rowV.getTotalSize() - (vRows.at(-1)?.end ?? 0));
  const padLeft = $derived(vCols[0]?.start ?? 0);
  const padRight = $derived($colV.getTotalSize() - (vCols.at(-1)?.end ?? 0));
  const tableWidth = $derived(RN_W + $colV.getTotalSize());

  $effect(() => {
    const last = vRows.at(-1)?.index;
    if (last !== undefined) onVisible?.(last);
  });
</script>

<!-- A scrolling region must take the keyboard's focus (axe scrollable-region-focusable): its cells hold no control. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="k-grid-wrap sqlx-gridwrap" tabindex="0" role="region" aria-label={label} bind:this={scroller}>
  <table
    class="k-grid sqlx-grid"
    {@attach px("width", tableWidth)}
    aria-rowcount={rowCount === -1 ? -1 : (rowCount ?? rows.length) + 1}
    aria-colcount={columns.length + 1}
  >
    <thead>
      <tr aria-rowindex={1}>
        <th class="rn" scope="col" {@attach px("width", RN_W)} aria-colindex={1}>{m.rowNumber()}</th>
        {#if padLeft > 0}<th class="pad" {@attach px("width", padLeft)} aria-hidden="true"></th>{/if}
        {#each vCols as c (c.key)}
          {@const col = columns[c.index]}
          {#if col}
            <th
              class="has-ty"
              class:num={isNumeric(col.type)}
              scope="col"
              {@attach px("width", c.size)}
              aria-colindex={c.index + 2}
              title={col.name}
            >
              <span class="nm">{col.name}</span><span class="ty">{col.type}</span>
            </th>
          {/if}
        {/each}
        {#if padRight > 0}<th class="pad" {@attach px("width", padRight)} aria-hidden="true"></th>{/if}
      </tr>
    </thead>
    <tbody>
      {#if padTop > 0}<tr class="pad" aria-hidden="true"><td {@attach px("height", padTop)}></td></tr>{/if}
      {#each vRows as r (r.key)}
        {@const row = rows[r.index]}
        <tr aria-rowindex={r.index + 2}>
          <td class="rn" aria-colindex={1}>{r.index + 1}</td>
          {#if padLeft > 0}<td class="pad" aria-hidden="true"></td>{/if}
          {#each vCols as c (c.key)}
            {@const col = columns[c.index]}
            {@const text = cellText(row?.[c.index])}
            <td class:num={col ? isNumeric(col.type) : false} aria-colindex={c.index + 2}>
              {#if text === null}<span class="nul">{m.nullValue()}</span>{:else}{text}{/if}
            </td>
          {/each}
          {#if padRight > 0}<td class="pad" aria-hidden="true"></td>{/if}
        </tr>
      {/each}
      {#if padBottom > 0}<tr class="pad" aria-hidden="true"><td {@attach px("height", padBottom)}></td></tr>{/if}
    </tbody>
  </table>
</div>
