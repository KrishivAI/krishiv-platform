<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A cell's result as a table of text, numbers at the right: a SQL cell's rows or a Python cell's data frame. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { isNumeric } from "#lib/sql/cells.ts";

  let {
    columns,
    types,
    rows,
    label,
  }: { columns: string[]; types: string[]; rows: (string | null)[][]; label: string } = $props();

  // "number" is a data frame's word for a fraction (Table Schema).
  const nums = $derived(types.map((t) => t === "number" || isNumeric(t)));
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="k-grid-wrap k-grid-wrap--bare nb-grid" tabindex="0" role="region" aria-label={label}>
  <table class="k-grid">
    <thead>
      <tr>
        {#each columns as col, ci (ci)}<th scope="col" class:num={nums[ci]}>{col}</th>{/each}
      </tr>
    </thead>
    <tbody>
      {#each rows as row, ri (ri)}
        <tr>
          {#each row as v, ci (ci)}
            <td class:num={nums[ci]} class:nb-null={v === null}>{v ?? m.nullValue()}</td>
          {/each}
        </tr>
      {/each}
    </tbody>
  </table>
</div>
