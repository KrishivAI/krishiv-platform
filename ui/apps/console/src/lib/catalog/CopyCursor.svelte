<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Copy tables": chosen in one table of a registered database, the column that says which of its rows are new. The
     person chooses it: a wrong one misses rows, and only they know which column grows. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/copytables.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { growsBy } from "./copytables.ts";
  import { foreignTableQuery } from "./external.ts";

  let {
    ws,
    cat,
    sch,
    table,
    value,
    error,
    onchange,
  }: {
    ws: string;
    /** The catalog's id. */
    cat: string;
    sch: string;
    table: string;
    /** The chosen column; empty before a choice. */
    value: string;
    error: string | undefined;
    onchange: (column: string) => void;
  } = $props();

  const detail = createQuery(() => ({ ...foreignTableQuery(ws, cat, sch, table), retry: false }));
  const columns = $derived(detail.data?.columns?.filter((c) => growsBy(c.type)) ?? []);
  /** Why there is nothing to choose, once the columns were asked for. */
  const nothing = $derived(
    !detail.data
      ? undefined
      : !detail.data.columns
        ? m.cursorHidden({ table })
        : columns.length === 0
          ? m.cursorNone({ table })
          : undefined,
  );
  const problem = $derived(nothing ?? error);
</script>

{#if detail.isError}
  <ErrorState read error={detail.error} onRetry={() => detail.refetch()} />
{:else}
  <Field label={m.cursor({ table })} help={m.cursorHelp()} {...problem && { error: problem }}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select
          class="k-select"
          {...at}
          {value}
          disabled={detail.isPending}
          onchange={(e) => onchange(e.currentTarget.value)}
        >
          <option value="">{detail.isPending ? m.cursorReading() : m.cursorChoose()}</option>
          {#each columns as c (c.name)}<option value={c.name}>{c.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
{/if}
