<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "What happens with the rows" of a query that a job runs: they replace a table's, are added to them, or fail the
     run. Absent for a text that writes by itself (`rows-to.svelte.ts` holds the answers). -->
<script lang="ts">
  import "#lib/jobs/jobs.css";
  import { createQuery } from "@tanstack/svelte-query";
  import { REST_MS, searchQuery } from "#lib/catalog/namesearch.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import Field from "#lib/ui/Field.svelte";
  import type { RowsTo } from "./rows-to.svelte.ts";
  import { ROWS, type Rows } from "./schedule-rows.ts";

  let {
    ws,
    to,
    tried,
    missing,
  }: {
    /** The id of the workspace the job is made in, once it is known: only its tables are offered. */
    ws: string | undefined;
    to: RowsTo;
    /** The form was sent: a table name that is not whole is said to be wrong. */
    tried: boolean;
    /** The table that was looked up and is not there. */
    missing: string | undefined;
  } = $props();

  const id = $props.id();
  const LABELS: Record<Rows, [() => string, () => string]> = {
    replace: [m.rowsReplace, m.rowsReplaceHelp],
    add: [m.rowsAdd, m.rowsAddHelp],
    check: [m.rowsCheck, m.rowsCheckHelp],
  };

  // The names offered under the field: asked for once the typing rests.
  let typed = $state("");
  $effect(() => {
    const now = to.name;
    const rest = setTimeout(() => (typed = now), REST_MS);
    return () => clearTimeout(rest);
  });
  const names = createQuery(() => ({
    ...searchQuery(ws ?? "", typed),
    enabled: to.needsTable && typed !== "" && ws !== undefined,
  }));
  const offered = $derived((names.data?.items ?? []).filter((i) => i.kind === "table").map((i) => i.full_name));
  const wrong = $derived(
    tried && !to.complete
      ? m.tableNeeded()
      : missing !== undefined && missing === to.name
        ? m.tableMissing()
        : undefined,
  );
</script>

{#if to.asked}
  <fieldset class="sch-rows">
    <legend class="k-label">{m.rowsTitle()}</legend>
    {#each ROWS as value (value)}
      <label>
        <input
          type="radio"
          name="{id}-rows"
          {value}
          bind:group={to.rows}
          aria-describedby="{id}-{value}-h"
          aria-labelledby="{id}-{value}"
        />
        <span id="{id}-{value}">{LABELS[value][0]()}</span>
        <span class="help" id="{id}-{value}-h">{LABELS[value][1]()}</span>
      </label>
    {/each}
  </fieldset>
  {#if to.needsTable}
    <Field label={m.table()} help={m.tableHelp()} hint={m.tableHint()} error={wrong}>
      {#snippet control(at)}
        <input
          class="k-input"
          {...at}
          bind:value={to.table}
          list="{id}-tables"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
        />
      {/snippet}
    </Field>
    <datalist id="{id}-tables">
      {#each offered as name (name)}<option value={name}></option>{/each}
    </datalist>
  {/if}
{/if}
