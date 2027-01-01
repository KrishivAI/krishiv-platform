<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New chart": a saved query, how to show it and its name, with its rows below. The columns are chosen from the
     result: the first that is not a number across, the first number up. -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { Panel, Source, Viz } from "./document.ts";
  import type { Draft } from "./drafts.svelte.ts";
  import { savedQueriesQuery } from "./edit-queries.ts";
  import { showable, SIZES, vizAs, type Form } from "./edit.ts";
  import { isNumeric } from "#lib/sql/cells.ts";
  import { expired, NOT_A_READ, panelRowsQuery, panelStatementQuery } from "./queries.ts";
  import { MOST } from "./rows.ts";
  import { savedMark, savedQueryQuery } from "./saved.ts";
  import Tile from "./Tile.svelte";

  let {
    ws,
    now,
    draftOf,
    noCompute,
    waiting,
    start,
    add,
    close,
  }: {
    ws: string;
    now: number;
    /** The run of a query that is not saved yet. */
    draftOf: (source: Source) => Draft | undefined;
    /** No compute can run it. */
    noCompute: boolean;
    /** It runs as soon as the compute is known. */
    waiting: boolean;
    start: (source: Source) => void;
    /** Takes the panel, the query it reads and whether this window is still open; says why it cannot be added. */
    add: (
      panel: { title: string; source: Source; viz: Viz },
      document: unknown,
      still: () => boolean,
    ) => Promise<string>;
    close: () => void;
  } = $props();

  const uid = $props.id();
  const queries = createQuery(() => savedQueriesQuery(ws));
  let name = $state("");
  let form = $state<Form>("bar");
  /** As typed; null follows the query's title. */
  let typed = $state<string | null>(null);
  /** The column whose numbers are shown; null takes the first that is not an id, as one that the rows no longer have does. */
  let picked = $state<string | null>(null);
  let sent = $state(false);
  let refused = $state("");
  let adding = $state(false);
  let open = true;
  onDestroy(() => (open = false));

  const query = $derived(queries.data?.find((q) => q.name === name));
  const title = $derived(typed ?? (query ? query.title || query.name : ""));
  /** Whether it reads the period is in its text, which a run or the dashboard may not have read yet. */
  const saved = createQuery(() => ({ ...savedQueryQuery(ws, name), staleTime: 0, enabled: name !== "" }));
  const source = $derived<Source>({ type: "saved_query", name });
  /** Somebody saved the query since it was run: its rows are not those of the chart that would be added. */
  const outdated = (of: Draft, stored: Parameters<typeof savedMark>[0] | undefined) =>
    of.state !== "starting" && of.saved !== undefined && stored !== undefined && of.saved !== savedMark(stored);
  const draft = $derived.by(() => {
    const held = name === "" ? undefined : draftOf(source);
    return held && outdated(held, saved.data) ? undefined : held;
  });
  const run = $derived(draft?.state === "ran" ? { panel: "new", ...draft.run, saved: draft.saved } : undefined);
  const id = $derived(run?.statement_id ?? undefined);
  const statement = createQuery(() => panelStatementQuery(ws, id));
  const rows = createQuery(() => panelRowsQuery(ws, id, MOST[form], statement.data?.state === "succeeded"));
  const columns = $derived(rows.isPlaceholderData ? undefined : rows.data?.columns);
  const numbers = $derived(
    showable(columns ?? [])
      .filter((c) => isNumeric(c.type))
      .map((c) => c.name),
  );
  const number = $derived(picked !== null && numbers.includes(picked) ? picked : null);
  const viz = $derived(
    vizAs(form, number === null ? { type: "table" } : { type: "number", value: number }, columns ?? []),
  );
  const shown = $derived(viz.type === "number" ? viz.value : viz.type === "bar" || viz.type === "line" ? viz.y[0] : "");
  const drawn = $derived(
    viz.type === "table" ||
      (viz.type === "number" && viz.value !== "") ||
      ((viz.type === "bar" || viz.type === "line") && viz.x !== "" && viz.y.length > 0),
  );
  const failed = $derived(
    run?.error_class ||
      statement.isError ||
      rows.isError ||
      statement.data?.state === "failed" ||
      statement.data?.state === "cancelled",
  );
  const writes = $derived(statement.data?.error?.class === NOT_A_READ);
  /** What is said in place of the rows. */
  const hint = $derived.by(() => {
    if (name === "") return e.previewEmpty();
    if (noCompute) return e.hintNoCompute();
    if (!draft) return waiting ? undefined : e.hintRun();
    if (draft.state === "parameters") return e.needValue();
    return columns && !drawn ? e.needNumbers() : undefined;
  });
  const busy = $derived(waiting || draft?.state === "starting");
  /** Nothing is run before it is asked for: arrow keys in the list pass queries nobody means to run. After that only
   * where there are no rows; an answer that was not read has a button of its own. */
  const offered = $derived.by(() => {
    if (name === "" || busy) return false;
    if (draft?.state !== "ran") return true;
    return failed && !statement.isError && (!rows.isError || expired(rows.error));
  });
  let preview = $state<HTMLElement>();
  function ask() {
    refused = "";
    // The button goes once there are rows; who pressed it with the keyboard stays where they come.
    preview?.focus();
    start(source);
  }
  /** Why it cannot be added yet. */
  const wrong = $derived.by(() => {
    if (name === "") return e.needQuery();
    if (title.trim() === "") return e.needName();
    if (draft?.state === "parameters") return e.needValue();
    if (writes) return e.needReads();
    if (!saved.data) return saved.isError ? e.needRows() : e.needWait();
    if (draft?.state === "starting" || (waiting && !noCompute)) return e.needWait();
    // Its text is only checked by a run, so a table is not added without one either.
    if (!draft) return noCompute ? e.needCompute() : e.needRun();
    // Only its end says that it reads; a table is drawn without any columns.
    if (columns) return drawn ? "" : e.needNumbers();
    return failed ? e.needRows() : e.needWait();
  });
  const panel = $derived<Panel>({ id: "new", title, grid: { x: 0, y: 0, ...SIZES[form], w: 12 }, source, viz });

  function pick(next: string) {
    name = next;
    picked = null;
    sent = false;
    refused = "";
  }

  async function submit() {
    if (adding) return;
    sent = true;
    refused = "";
    if (wrong !== "" || !draft) return;
    const seen = draft;
    const made = { title: title.trim(), source, viz };
    adding = true;
    try {
      // What is added is what the server has: the rows shown must be of that query and version.
      const { data, isError } = await saved.refetch();
      if (!open) return;
      if (isError || !data) refused = e.needRows();
      else if (outdated(seen, data)) refused = e.queryChanged();
      else refused = await add(made, data.document, () => open);
    } finally {
      adding = false;
    }
  }

  const FORMS: readonly [Form, () => string][] = [
    ["bar", e.formBar],
    ["line", e.formLine],
    ["table", e.formTable],
    ["number", e.formOne],
  ];
</script>

{#snippet act()}
  {#if offered}
    <button type="button" class="k-btn k-btn--sm" disabled={noCompute} onclick={ask}>
      <Icon name="play" small />{draft ? e.runAgain() : e.run()}
    </button>
  {/if}
{/snippet}

<FormDialog open title={e.newChart()} action={e.add()} busy={adding} onclose={close} onsubmit={submit}>
  {#snippet notice()}
    {#if refused || (sent && wrong)}<p class="k-field-msg db-wrong" role="alert">{refused || wrong}</p>{/if}
  {/snippet}
  <div class="k-field">
    <label class="k-label" for="{uid}-query">{e.chartQuery()}</label>
    <span class="k-select-wrap">
      <select
        class="k-select"
        id="{uid}-query"
        value={name}
        aria-invalid={sent && name === ""}
        disabled={!queries.data}
        onchange={(event) => pick(event.currentTarget.value)}
      >
        {#if name === ""}<option value="">{e.chooseQuery()}</option>{/if}
        {#each queries.data ?? [] as q (q.name)}<option value={q.name}>{q.title || q.name}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    {#if queries.data?.length === 0}<span class="help">{e.noQueriesYet()}</span>{/if}
  </div>
  {#if queries.isError}<ErrorState error={queries.error} onRetry={() => queries.refetch()} />{/if}
  <div class="db-pair">
    <div class="k-field">
      <label class="k-label" for="{uid}-form">{e.formLabel()}</label>
      <span class="k-select-wrap">
        <select class="k-select" id="{uid}-form" bind:value={form}>
          {#each FORMS as [value, label] (value)}<option {value}>{label()}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </div>
    <div class="k-field">
      <label class="k-label" for="{uid}-name">{e.nameLabel()}</label>
      <input
        class="k-input"
        id="{uid}-name"
        autocomplete="off"
        maxlength="200"
        aria-invalid={sent && name !== "" && title.trim() === ""}
        value={title}
        oninput={(event) => (typed = event.currentTarget.value)}
      />
    </div>
    {#if form !== "table" && numbers.length > 1}
      <div class="k-field">
        <label class="k-label" for="{uid}-number">{e.valueLabel()}</label>
        <span class="k-select-wrap">
          <select
            class="k-select"
            id="{uid}-number"
            value={shown}
            onchange={(event) => (picked = event.currentTarget.value)}
          >
            {#each numbers as column (column)}<option value={column}>{column}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
    {/if}
  </div>
  <div class="db-preview" role="group" tabindex="-1" aria-labelledby="{uid}-preview" bind:this={preview}>
    <span class="k-label" id="{uid}-preview">{e.previewLabel()}</span>
    <div class="db-flow">
      <Tile {ws} {panel} {run} {hint} renewing={false} {now} retry={() => start(source)} flow {act} />
    </div>
  </div>
</FormDialog>
