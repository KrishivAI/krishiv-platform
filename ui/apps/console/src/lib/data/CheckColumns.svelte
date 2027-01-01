<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The columns found in the first rows of a file: name, type and first value. "Change types" opens the types and how
     the file is read. Values that do not fit a type are raised one column at a time, and the person says what happens
     to them: nothing is made empty silently. -->
<script lang="ts">
  import {
    ENCODINGS,
    loadType,
    PREVIEW_ROWS,
    SEPARATORS,
    typesFor,
    writtenType,
    type BadChoice,
    type BadValues,
    type ColumnPlan,
    type ReadOptions,
  } from "#lib/catalog/newtable.ts";
  import * as m from "#lib/i18n/gen/add-data.ts";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ChoiceRows from "./ChoiceRows.svelte";

  const id = $props.id();
  let {
    options = $bindable(),
    plans = $bindable(),
    bad,
    values,
    checked,
    oversized,
    stale,
    disabled,
  }: {
    options: ReadOptions;
    /** What each column becomes; none while no row was read, and then only how the file is read is shown. */
    plans: ColumnPlan[];
    /** For each column, its values that do not fit its type. */
    bad: readonly BadValues[];
    /** For each column, the text of its values. */
    values: readonly (readonly (string | null)[])[];
    /** How many rows were read. */
    checked: number;
    oversized: boolean;
    /** The options changed since the rows were read. */
    stale: boolean;
    /** A load was sent: everything stays as it was sent. */
    disabled: boolean;
  } = $props();

  let editing = $state(false);
  const open = $derived(editing || stale || plans.length === 0);
  const leftOut = $derived(plans.filter((c) => loadType(c.read) === undefined).map((c) => c.name));
  const rounds = $derived(
    plans.some((c) => c.choice !== "text" && c.type.startsWith("decimal") && c.type !== (loadType(c.read) ?? c.read)),
  );
  const SEPARATOR: Record<string, () => string> = {
    ",": m.sepComma,
    ";": m.sepSemicolon,
    "\t": m.sepTab,
    "|": m.sepPipe,
  };

  function set(i: number, change: Partial<ColumnPlan>) {
    const c = plans[i];
    if (c) plans[i] = { ...c, ...change };
  }
  const answers = (count: number): { value: BadChoice; label: string }[] => [
    { value: "empty", label: count === 1 ? m.emptyOne() : m.emptyMany() },
    { value: "text", label: m.badText() },
    { value: "stop", label: m.badStop() },
  ];
  const first = (i: number) => values[i]?.find((v) => v !== null) ?? "";
</script>

{#snippet select(
  attrs: object,
  value: string,
  choices: readonly (readonly [string, string])[],
  onpick: (v: string) => void,
)}
  <span class="k-select-wrap">
    <select class="k-select" {...attrs} {disabled} {value} onchange={(e) => onpick(e.currentTarget.value)}>
      {#each choices as [v, label] (v)}<option value={v}>{label}</option>{/each}
    </select><Icon name="cd" small />
  </span>
{/snippet}

{#if open}
  <div class="ad-stack" role="group" aria-label={m.howRead()}>
    <div class="k-form-row">
      <Field label={m.format()}>
        {#snippet control(at)}
          {@render select(
            at,
            options.format,
            [
              ["csv", m.formatCsv()],
              ["json", m.formatJson()],
              ["parquet", m.formatParquet()],
            ],
            (v) => (options.format = v as ReadOptions["format"]),
          )}
        {/snippet}
      </Field>
      {#if options.format === "csv"}
        <Field label={m.separator()}>
          {#snippet control(at)}
            {@render select(
              at,
              options.sep,
              SEPARATORS.map((s) => [s, SEPARATOR[s]?.() ?? s]),
              (v) => (options.sep = v as ReadOptions["sep"]),
            )}
          {/snippet}
        </Field>
        <Field label={m.encoding()}>
          {#snippet control(at)}
            {@render select(
              at,
              options.encoding,
              ENCODINGS.map((e) => [e, e]),
              (v) => (options.encoding = v as ReadOptions["encoding"]),
            )}
          {/snippet}
        </Field>
      {/if}
    </div>
    {#if options.format === "csv"}
      <label class="k-check"><input type="checkbox" bind:checked={options.header} {disabled} /> {m.header()}</label>
    {:else if options.format === "json"}
      <label class="k-check">
        <input type="checkbox" bind:checked={options.multiLine} {disabled} />
        {m.multiLine()}
      </label>
    {/if}
  </div>
{/if}

{#if plans.length > 0}
  <div class="columns">
    <table>
      <thead>
        <tr>
          <th scope="col">{m.column()}</th>
          <th scope="col">{m.type()}</th>
          <th scope="col">{m.firstValue()}</th>
        </tr>
      </thead>
      <tbody>
        {#each plans as c, i (i)}
          <tr>
            <th scope="row">{c.name}</th>
            <td>
              {#if loadType(c.read) === undefined}
                <span class="muted">{m.notLoaded({ type: c.read })}</span>
              {:else if open}
                {@render select(
                  {
                    "aria-label": m.typeOf({ column: c.name }),
                    "aria-invalid": (bad[i]?.count ?? 0) > 0 && c.choice !== "empty" ? "true" : undefined,
                  },
                  c.type,
                  typesFor(c.read, c.type).map((t) => [t, t]),
                  (type) => set(i, { type, choice: undefined }),
                )}
              {:else}{writtenType(c)}{/if}
            </td>
            <td class="value"><span>{first(i)}</span></td>
          </tr>
        {/each}
      </tbody>
    </table>
    {#if !stale}
      <button
        class="k-btn k-btn--ghost k-btn--sm"
        type="button"
        aria-expanded={editing}
        {disabled}
        onclick={() => (editing = !editing)}
      >
        {editing ? m.typesDone() : m.changeTypes()}
      </button>
    {/if}
  </div>
  {#if leftOut.length > 0}
    <div class="raised">
      <Icon name="warn" />
      <p>{m.leftOut({ count: leftOut.length, columns: leftOut.join(", ") })}</p>
    </div>
  {/if}
  {#each plans as c, i (i)}
    {@const b = bad[i]}
    {#if b?.example}
      <div>
        <div class="raised">
          <Icon name="warn" />
          <h2 id="{id}-{i}">{m.badTitle({ count: b.count, column: c.name, type: c.type })}</h2>
          <p>
            {b.count === 1 ? m.badOne(b.example) : m.badMany(b.example)}
            {#if checked >= PREVIEW_ROWS}{m.firstRows({ count: checked })}{/if}
          </p>
        </div>
        <ChoiceRows
          labelledby="{id}-{i}"
          choices={answers(b.count)}
          value={c.choice}
          {disabled}
          onchoose={(choice) => set(i, { choice })}
        />
      </div>
    {/if}
  {/each}
  {#if oversized}<p class="muted">{m.oversizedRow()}</p>{/if}
  {#if rounds}<p class="muted">{m.decimalRounds()}</p>{/if}
{/if}

<style>
  .columns {
    display: grid;
    justify-items: start;
    gap: var(--space-3);
  }
  /* Its words start where the table does, not its unseen edge. */
  .columns > .k-btn--ghost {
    margin-inline-start: -11px;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    table-layout: fixed;
  }
  th,
  td {
    padding: 10px var(--space-3) 10px 0;
    border-bottom: 1px solid var(--border);
    font: var(--t-data);
    text-align: start;
    overflow-wrap: anywhere;
    vertical-align: middle;
  }
  thead th {
    color: var(--muted);
    font: 400 13px/18px var(--font-text);
  }
  .value span {
    display: -webkit-box;
    overflow: hidden;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
  }
  .muted {
    color: var(--muted);
  }
  .raised {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: var(--space-1) var(--space-3);
    margin-bottom: var(--space-4);
  }
  .raised > :global(.i) {
    margin-top: 2px;
    color: var(--warn);
  }
  .raised > :not(:global(.i)) {
    grid-column: 2;
  }
  h2 {
    margin: 0;
    font: 600 16px/22px var(--font-text);
    overflow-wrap: anywhere;
  }
  @media (max-width: 767px) {
    .k-check {
      min-height: 44px;
    }
  }
</style>
