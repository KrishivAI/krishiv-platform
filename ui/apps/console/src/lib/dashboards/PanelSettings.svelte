<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The settings of one panel: its title, where its rows come from, how they are shown, and its place for who does
     not drag. Every change goes to the page, which keeps what to undo. -->
<script lang="ts">
  import { tick } from "svelte";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import { isNumeric } from "#lib/sql/cells.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { Grid, Panel, PanelRun, Source, Viz } from "./document.ts";
  import type { SavedQuerySummary } from "./edit-queries.ts";
  import { savedQueryQuery, sqlOf } from "./saved.ts";
  import { filledIn, showable, vizAs, type Form, type PanelPatch, type Raw } from "./edit.ts";
  import { panelRowsQuery, panelStatementQuery } from "./queries.ts";
  import { MAX_SERIES, MOST, type Rows } from "./rows.ts";

  let {
    ws,
    panel,
    raw,
    run,
    running,
    queries,
    queriesError,
    patch,
    fill,
    place,
    start,
    remove,
    back,
  }: {
    ws: string;
    panel: Panel;
    /** The panel as it stands in the document. */
    raw: Raw;
    /** The run that the panel shows, to know its columns. */
    run: PanelRun | undefined;
    running: boolean;
    queries: readonly SavedQuerySummary[] | undefined;
    queriesError: unknown;
    /** Changes with the same key in a row are undone together. */
    patch: (p: PanelPatch, key?: string) => void;
    /** Fields guessed from the columns: not a step to undo. */
    fill: (viz: Viz) => void;
    place: (grid: Grid) => void;
    /** Runs the panel's query; undefined when no compute can. */
    start: (() => void) | undefined;
    remove: () => void;
    back: () => void;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  const id = $derived(run?.statement_id ?? undefined);
  const statement = createQuery(() => panelStatementQuery(ws, id));
  const done = $derived(statement.data?.state === "succeeded");
  const most = $derived(MOST[panel.viz.type]);
  const sourceKey = (s: Source) => (s.type === "saved_query" ? `query ${s.name}` : s.type);
  /** What each statement read here was run for: a saved query by its name, or the SQL of the panel. */
  const ranOf: Record<string, string> = {};
  const rows = createQuery(() => {
    const now = sourceKey(panel.source);
    if (id) ranOf[id] = now;
    return {
      ...panelRowsQuery(ws, id, most, done && most > 0),
      placeholderData: (before: Rows | undefined, last?: { queryKey: readonly unknown[] }) =>
        ranOf[String(last?.queryKey.at(-2))] === now ? before : undefined,
    };
  });
  /** While the SQL is edited the columns of its last run stay to choose from; those of another query do not. */
  const columns = $derived(rows.data && showable(rows.data.columns));
  const numbers = $derived(columns?.filter((c) => isNumeric(c.type)).map((c) => c.name) ?? []);

  $effect(() => {
    if (!done || !rows.data || rows.isPlaceholderData) return;
    const next = filledIn(raw, rows.data.columns);
    if (next) fill(next);
  });

  const FORMS: readonly [Form, () => string][] = [
    ["number", e.formNumber],
    ["line", e.formLine],
    ["bar", e.formBar],
    ["table", e.formTable],
  ];
  const empty = (viz: Viz): Viz =>
    viz.type === "number"
      ? { ...viz, value: "" }
      : viz.type === "line" || viz.type === "bar"
        ? { ...viz, x: "", y: [] }
        : viz;
  const titleOf = (name: string) => {
    const q = queries?.find((one) => one.name === name);
    return q ? q.title || q.name : name;
  };

  function pick(name: string) {
    const before = panel.source.type === "saved_query" ? titleOf(panel.source.name) : "";
    patch({
      source: { type: "saved_query", name },
      viz: empty(panel.viz),
      ...(panel.title === "" || panel.title === before ? { title: titleOf(name) } : {}),
    });
  }

  async function from(type: "saved_query" | "sql") {
    if (panel.source.type === type) return;
    if (type === "saved_query") {
      patch({ source: { type, name: "" }, viz: empty(panel.viz) });
      return;
    }
    const was: Source = panel.source;
    let sql = "";
    if (was.type === "saved_query" && was.name !== "") {
      // Starting from the saved query's text is a help; without it the field is empty.
      sql = await client.fetchQuery(savedQueryQuery(ws, was.name)).then(sqlOf, () => "");
    }
    // The person may have left the panel while the text was on its way: there is no panel then.
    if ((panel as Panel | undefined)?.source !== was) return;
    const ran = id;
    patch({ source: { type, sql } });
    // Its text is the SQL now, so its columns stay to choose from.
    if (ran && sql !== "") ranOf[ran] = sourceKey({ type, sql });
  }

  const listed = (names: readonly string[], now: string) =>
    now === "" || names.includes(now) ? names : [now, ...names];

  function series(name: string, on: boolean) {
    const viz = panel.viz;
    if (viz.type !== "line" && viz.type !== "bar") return;
    patch({ viz: { ...viz, y: on ? [...viz.y, name] : viz.y.filter((one) => one !== name) } });
  }

  const SIDES: readonly ["x" | "y" | "w" | "h", () => string, number][] = [
    ["x", e.columnLabel, 1],
    ["y", e.rowLabel, 1],
    ["w", e.widthLabel, 0],
    ["h", e.heightLabel, 0],
  ];
  async function side(field: HTMLInputElement, which: "x" | "y" | "w" | "h", from: number) {
    const n = field.valueAsNumber;
    if (Number.isInteger(n)) place({ ...panel.grid, [which]: n - from });
    // A place that the grid refuses leaves the panel where it was: the field says so again.
    await tick();
    field.value = String(panel.grid[which] + from);
  }
</script>

{#snippet column(
  label: string,
  now: string,
  names: readonly string[] | undefined,
  key: string,
  set: (name: string) => void,
)}
  <div class="k-field">
    <label class="k-label" for="{uid}-{key}">{label}</label>
    {#if names}
      <span class="k-select-wrap">
        <select class="k-select" id="{uid}-{key}" value={now} onchange={(event) => set(event.currentTarget.value)}>
          {#if now === ""}<option value=""></option>{/if}
          {#each listed(names, now) as name (name)}<option value={name}>{name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {:else}
      <input class="k-input mono" id="{uid}-{key}" value={now} oninput={(event) => set(event.currentTarget.value)} />
    {/if}
  </div>
{/snippet}

{#snippet runs(ready: boolean)}
  <div>
    <button type="button" class="k-btn k-btn--sm" disabled={running || !start || !ready} onclick={() => start?.()}>
      <Icon name="play" small />{running ? e.running() : e.run()}
    </button>
  </div>
{/snippet}

<header class="de-head">
  <h2>{e.panelSettings()}</h2>
  <button class="k-btn k-btn--ghost k-btn--sm" onclick={back}>{e.back()}</button>
</header>
<div class="de-body">
  <div class="k-field">
    <label class="k-label" for="panel-title">{e.titleLabel()}</label>
    <input
      class="k-input"
      id="panel-title"
      value={panel.title}
      oninput={(event) => patch({ title: event.currentTarget.value }, `title ${panel.id}`)}
    />
  </div>

  {#if panel.viz.type === "text"}
    <div class="k-field">
      <label class="k-label" for="{uid}-text">{e.textLabel()}</label>
      <textarea
        class="k-textarea"
        id="{uid}-text"
        rows="8"
        aria-describedby="{uid}-text-help"
        value={panel.viz.markdown}
        oninput={(event) => patch({ viz: { type: "text", markdown: event.currentTarget.value } }, `text ${panel.id}`)}
      ></textarea>
      <span class="help" id="{uid}-text-help">{e.textHelp()}</span>
    </div>
  {:else}
    <div class="k-field" role="group" aria-labelledby="{uid}-source">
      <span class="k-label" id="{uid}-source">{e.sourceLabel()}</span>
      <div class="k-seg">
        <button type="button" aria-pressed={panel.source.type !== "sql"} onclick={() => from("saved_query")}>
          {e.sourceQuery()}
        </button>
        <button type="button" aria-pressed={panel.source.type === "sql"} onclick={() => from("sql")}>
          {e.sourceSql()}
        </button>
      </div>
    </div>
    {#if panel.source.type === "sql"}
      {@const sql = panel.source.sql}
      <div class="k-field">
        <label class="k-label" for="{uid}-sql">{e.sqlLabel()}</label>
        <textarea
          class="k-textarea mono"
          id="{uid}-sql"
          rows="7"
          spellcheck="false"
          value={sql}
          oninput={(event) => patch({ source: { type: "sql", sql: event.currentTarget.value } }, `sql ${panel.id}`)}
        ></textarea>
        {@render runs(sql.trim() !== "")}
      </div>
    {:else}
      {@const name = panel.source.type === "saved_query" ? panel.source.name : ""}
      <div class="k-field">
        <label class="k-label" for="{uid}-query">{e.queryLabel()}</label>
        <span class="k-select-wrap">
          <select
            class="k-select"
            id="{uid}-query"
            value={name}
            disabled={!queries}
            onchange={(event) => pick(event.currentTarget.value)}
          >
            {#if name === ""}<option value="">{e.chooseQuery()}</option>{/if}
            {#if name !== "" && !queries?.some((q) => q.name === name)}
              <option value={name}>{queries ? e.missingOption({ name }) : name}</option>
            {/if}
            {#each queries ?? [] as q (q.name)}<option value={q.name}>{q.title || q.name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
        {@render runs(name !== "")}
        {#if queries?.length === 0}<span class="help">{e.queriesNone()}</span>{/if}
      </div>
      {#if queriesError}<ErrorState error={queriesError} />{/if}
    {/if}

    <div class="k-field" role="group" aria-labelledby="{uid}-form">
      <span class="k-label" id="{uid}-form">{e.formLabel()}</span>
      <div class="k-seg">
        {#each FORMS as [form, label] (form)}
          <button
            type="button"
            aria-pressed={panel.viz.type === form}
            onclick={() => {
              if (panel.viz.type !== form) patch({ viz: vizAs(form, panel.viz, columns ?? []) });
            }}
          >
            {label()}
          </button>
        {/each}
      </div>
    </div>

    {#if panel.viz.type === "number"}
      {@render column(e.valueLabel(), panel.viz.value, columns && numbers, "value", (value) =>
        patch({ viz: { type: "number", value } }, `value ${panel.id}`),
      )}
    {:else if panel.viz.type === "line" || panel.viz.type === "bar"}
      {@const viz = panel.viz}
      {@render column(
        e.acrossLabel(),
        viz.x,
        columns?.map((c) => c.name),
        "x",
        (x) => patch({ viz: { ...viz, x } }, `x ${panel.id}`),
      )}
      {#if columns}
        <fieldset class="k-field">
          <legend class="k-label">{e.seriesLabel()}</legend>
          <div class="de-checks">
            {#each [...viz.y.filter((name) => !numbers.includes(name)), ...numbers] as name (name)}
              {@const on = viz.y.includes(name)}
              <label class="k-check">
                <input
                  type="checkbox"
                  checked={on}
                  disabled={on ? viz.y.length === 1 : viz.y.length >= MAX_SERIES}
                  onchange={(event) => series(name, event.currentTarget.checked)}
                /><span class="mono">{name}</span>
              </label>
            {/each}
          </div>
          {#if viz.y.length >= MAX_SERIES}<span class="help">{e.atMostSeries({ n: MAX_SERIES })}</span>{/if}
        </fieldset>
      {:else}
        <div class="k-field">
          <label class="k-label" for="{uid}-y">{e.seriesLabel()}</label>
          <input
            class="k-input mono"
            id="{uid}-y"
            aria-describedby="{uid}-y-help"
            value={viz.y.join(", ")}
            onchange={(event) =>
              patch({
                viz: {
                  ...viz,
                  y: [...new Set(event.currentTarget.value.split(",").map((s) => s.trim()))]
                    .filter((s) => s !== "")
                    .slice(0, MAX_SERIES),
                },
              })}
          />
          <span class="help" id="{uid}-y-help">{e.columnsHelp()} {e.seriesHelp()}</span>
        </div>
      {/if}
    {/if}
  {/if}

  <fieldset class="k-field">
    <legend class="k-label">{e.placeLabel()}</legend>
    <div class="de-place">
      {#each SIDES as [which, label, first] (which)}
        <label>
          <span>{label()}</span>
          <input
            class="k-input"
            type="number"
            min="1"
            max={which === "x" || which === "w" ? 12 : undefined}
            value={panel.grid[which] + first}
            onchange={(event) => side(event.currentTarget, which, first)}
          />
        </label>
      {/each}
    </div>
  </fieldset>

  <div>
    <button type="button" class="k-btn k-btn--sm k-btn--danger" onclick={remove}>{e.remove()}</button>
  </div>
</div>
