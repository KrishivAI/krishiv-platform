<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The form of an alert, for a new one and for an edit. It shows the text of the chosen saved query and sends the
     version shown: the alert keeps a copy of that text and runs it as the person who saves, so nobody saves a text they
     did not see. When the query has another version by then (`KRISHIV_ALERT_QUERY_MOVED`), the form reads it again and
     shows what changed. -->
<script lang="ts" module>
  import type { Raw } from "./document.ts";
  export type AlertSave = { name: string; doc: Raw; queryVersion: number; note: string };
</script>

<script lang="ts">
  import "#lib/queries/queries.css";
  import "./alerts.css";
  import { tick, type Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { nameOf } from "#lib/dashboards/edit.ts";
  import { savedQueriesQuery } from "#lib/dashboards/edit-queries.ts";
  import { savedQueryQuery } from "#lib/dashboards/saved.ts";
  import * as m from "#lib/i18n/gen/alerts-edit.ts";
  import * as d from "#lib/i18n/gen/alerts-detail.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Cost from "./Cost.svelte";
  import type { Condition, Reduce } from "./document.ts";
  import {
    check,
    documentOf,
    everyMinutes,
    holdSeconds,
    readNumber,
    serverProblems,
    type AlertValues,
    type Problem,
  } from "./form.ts";
  import { queryVersionQuery } from "./queries.ts";
  import { readQuery } from "./query.ts";
  import SqlDiff from "./SqlDiff.svelte";
  import { conditionText, everyText, holdText, noDataText } from "./text.ts";

  let {
    ws,
    values = $bindable(),
    saved,
    busy,
    error,
    onsubmit,
    cancel,
  }: {
    ws: string;
    values: AlertValues;
    /** An edit: the document as read, and the saved query and its version whose text the alert runs. */
    saved?: { document: Raw; query: string; queryVersion: number };
    busy: boolean;
    error: unknown;
    /** Rejects when the server refuses the save; the refusal comes back as `error`. */
    onsubmit: (save: AlertSave) => Promise<unknown>;
    cancel: Snippet;
  } = $props();

  const id = $props.id();
  let form = $state<HTMLFormElement>();
  let tried = $state(false);
  let note = $state("");
  let more = $state(false);
  // The name follows the title until somebody types one.
  let typed = $state<string | null>(null);
  const name = $derived(saved ? values.name : (typed ?? nameOf(values.title)));

  const choices = createQuery(() => savedQueriesQuery(ws));
  const chosen = createQuery(() => ({
    ...savedQueryQuery(ws, values.query),
    enabled: values.query !== "",
    staleTime: 0,
  }));
  const query = $derived(values.query === "" ? undefined : chosen.data);
  const shown = $derived(query ? readQuery(query.document) : undefined);
  const declared = $derived(shown?.parameters ?? []);
  // The query the alert has may be gone from the list: it stays a choice, and its error says why.
  const names = $derived((choices.data ?? []).map((q) => ({ name: q.name, title: q.title })));
  const lost = $derived(
    values.query !== "" && choices.data !== undefined && !names.some((q) => q.name === values.query),
  );

  // The text first seen of the chosen query: a later version shows as a change made while the form was open.
  let first = $state.raw<{ name: string; version: number; sql: string } | undefined>();
  $effect(() => {
    if (query && shown && first?.name !== query.name)
      first = { name: query.name, version: query.version, sql: shown.sql };
  });
  const moved = $derived(query !== undefined && first?.name === query.name && first.version !== query.version);
  const newer = $derived(
    !moved && saved !== undefined && query?.name === saved.query && query.version !== saved.queryVersion,
  );
  const copy = createQuery(() => ({
    ...queryVersionQuery(ws, query?.id ?? "", saved?.queryVersion ?? 0),
    enabled: newer,
  }));

  const problems = $derived(tried ? check({ ...values, name }, declared, !saved) : []);
  const bad = (p: Problem): boolean => problems.includes(p);
  const refusal = $derived(error instanceof ApiError ? error : undefined);
  const queryMoved = $derived(refusal?.errorClass === "KRISHIV_ALERT_QUERY_MOVED");
  const nameTaken = $derived(refusal?.errorClass === "KRISHIV_OBJECT_NAME_TAKEN");
  const refused = $derived(refusal?.status === 400 ? serverProblems(refusal.body?.details) : []);

  // The first choice of the condition is both its kind and the number taken from the column.
  const WHAT = { first: m.reduceFirst, min: m.reduceMin, max: m.reduceMax, sum: m.reduceSum, avg: m.reduceAvg };
  const what = $derived(values.kind === "any_rows" ? "any_rows" : values.reduce);
  function take(picked: string): void {
    if (picked === "any_rows") values.kind = picked;
    else {
      values.kind = "threshold";
      values.reduce = picked as Reduce;
    }
  }

  const condition = $derived.by((): Condition | undefined => {
    if (values.kind === "any_rows") return { type: "any_rows" };
    const threshold = readNumber(values.threshold);
    const column = values.column.trim();
    if (threshold === undefined || !column) return undefined;
    return { type: "threshold", column, reduce: values.reduce, operator: values.operator, threshold };
  });
  const every = $derived(everyMinutes(values));
  const hold = $derived(holdSeconds(values));

  /** A wrong field inside the closed part opens it first: a field nobody sees cannot take the focus. */
  async function toFirstWrong(): Promise<void> {
    if (bad("name") || bad("hold") || nameTaken) more = true;
    await tick();
    form?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  }
  $effect(() => {
    if (nameTaken && !busy) void toFirstWrong();
  });

  async function submit(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    if (busy) return;
    tried = true;
    const now = { ...$state.snapshot(values), name };
    if (!query || check(now, declared, !saved).length > 0) {
      await toFirstWrong();
      return;
    }
    try {
      await onsubmit({ name, doc: documentOf(now, declared, saved?.document), queryVersion: query.version, note });
    } catch (err) {
      if (err instanceof ApiError && err.errorClass === "KRISHIV_ALERT_QUERY_MOVED") await chosen.refetch();
    }
  }
</script>

{#snippet wrong(key: string, text: string)}
  <p class="k-field-msg" id="{id}-{key}-msg">{text}</p>
{/snippet}

<form class="k-form al-form k-measure--side" novalidate bind:this={form} onsubmit={submit}>
  <fieldset class="al-sides" disabled={busy}>
    <div class="al-stack al-fields">
      <div class="k-field" class:k-field--error={bad("title")}>
        <label class="k-label" for="{id}-title">{m.titleLabel()}</label>
        <input
          class="k-input"
          id="{id}-title"
          maxlength="200"
          autocomplete="off"
          bind:value={values.title}
          aria-invalid={bad("title")}
          aria-describedby={bad("title") ? `${id}-title-msg` : undefined}
        />
        {#if bad("title")}{@render wrong("title", m.titleMissing())}{/if}
      </div>
      <section class="k-panel" aria-labelledby="{id}-query-title">
        <div class="k-panel-head"><h2 id="{id}-query-title">{m.queryTitle()}</h2></div>
        <div class="k-panel-body al-stack">
          {#if choices.isError && !choices.data}
            <ErrorState read error={choices.error} onRetry={() => choices.refetch()} />
          {:else if choices.isPending}
            <Loading lines={2} />
          {:else}
            <div class="k-field" class:k-field--error={bad("query")}>
              <label class="k-label" for="{id}-query">{m.queryLabel()}</label>
              <span class="k-select-wrap">
                <select
                  class="k-select"
                  id="{id}-query"
                  bind:value={values.query}
                  aria-invalid={bad("query")}
                  aria-describedby="{id}-query-help{bad('query') ? ` ${id}-query-msg` : ''}"
                >
                  <option value="">{m.queryChoose()}</option>
                  {#if lost}<option value={values.query}>{values.query}</option>{/if}
                  {#each names as q (q.name)}<option value={q.name}>{q.title}</option>{/each}
                </select>
                <Icon name="cd" small />
              </span>
              <p class="help" id="{id}-query-help">{names.length === 0 ? m.queryNone() : m.queryHelp()}</p>
              {#if bad("query")}{@render wrong("query", m.queryMissing())}{/if}
            </div>
          {/if}
          {#if values.query !== ""}
            <!-- After a save refused for a moved query, a failed reload is shown too: the SQL kept is the old one. -->
            {#if chosen.isError && (!query || queryMoved)}
              <ErrorState read error={chosen.error} onRetry={() => chosen.refetch()} />
            {:else if !query || !shown}
              <Loading lines={3} />
            {:else}
              {#if moved && first}
                <p class="k-callout k-callout--warn" role="alert">
                  {m.queryMoved({ query: shown.title || query.name })}
                </p>
                <SqlDiff
                  before={first.sql}
                  after={shown.sql}
                  label={m.diffLabel({ query: shown.title || query.name })}
                />
              {:else if newer}
                <p class="k-callout">{m.queryNewer({ query: shown.title || query.name })}</p>
                {#if copy.data}
                  <SqlDiff
                    before={readQuery(copy.data.document).sql}
                    after={shown.sql}
                    label={m.diffLabel({ query: shown.title || query.name })}
                  />
                {/if}
              {/if}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre
                class="k-code qy-sql al-sql"
                tabindex="0"
                role="region"
                aria-label={m.queryTextLabel({ query: shown.title || query.name })}>{shown.sql}</pre>
              {#if declared.length > 0}
                <div class="al-grid">
                  {#each declared as p (p.name)}
                    {@const wrongHere = bad(`parameter:${p.name}`)}
                    <div class="k-field" class:k-field--error={wrongHere}>
                      <label class="k-label mono" for="{id}-p-{p.name}">{p.name}</label>
                      <input
                        class="k-input mono"
                        id="{id}-p-{p.name}"
                        autocomplete="off"
                        spellcheck="false"
                        placeholder={p.default ?? ""}
                        bind:value={values.parameters[p.name]}
                        aria-invalid={wrongHere}
                        aria-describedby="{id}-p-{p.name}-help{wrongHere ? ` ${id}-p-${p.name}-msg` : ''}"
                      />
                      <p class="help" id="{id}-p-{p.name}-help">
                        {p.default === null
                          ? m.parameterRequired({ type: p.type })
                          : m.parameterHelp({ type: p.type, value: p.default })}
                      </p>
                      {#if wrongHere}{@render wrong(`p-${p.name}`, m.parameterMissing({ name: p.name }))}{/if}
                    </div>
                  {/each}
                </div>
              {/if}
            {/if}
          {/if}
        </div>
      </section>

      <section class="k-panel" aria-labelledby="{id}-condition">
        <div class="k-panel-head"><h2 id="{id}-condition">{m.conditionTitle()}</h2></div>
        <div class="k-panel-body al-stack">
          <div class="al-when">
            <div class="k-field">
              <label class="k-label" for="{id}-kind">{m.kindLabel()}</label>
              <span class="k-select-wrap">
                <select class="k-select" id="{id}-kind" value={what} onchange={(e) => take(e.currentTarget.value)}>
                  {#each Object.entries(WHAT) as [value, label] (value)}<option {value}>{label()}</option>{/each}
                  <option value="any_rows">{m.kindAnyRows()}</option>
                </select>
                <Icon name="cd" small />
              </span>
            </div>
            {#if values.kind === "threshold"}
              <div class="k-field" class:k-field--error={bad("column")}>
                <label class="k-label" for="{id}-column">{m.columnLabel()}</label>
                <input
                  class="k-input mono"
                  id="{id}-column"
                  autocomplete="off"
                  spellcheck="false"
                  bind:value={values.column}
                  aria-invalid={bad("column")}
                  aria-describedby={bad("column") ? `${id}-column-msg` : undefined}
                />
                {#if bad("column")}{@render wrong("column", m.columnMissing())}{/if}
              </div>
              <div class="k-field">
                <label class="k-label" for="{id}-operator">{m.operatorLabel()}</label>
                <span class="k-select-wrap">
                  <select class="k-select" id="{id}-operator" bind:value={values.operator}>
                    <option value="gt">{m.opGt()}</option>
                    <option value="gte">{m.opGte()}</option>
                    <option value="lt">{m.opLt()}</option>
                    <option value="lte">{m.opLte()}</option>
                    <option value="eq">{m.opEq()}</option>
                    <option value="ne">{m.opNe()}</option>
                  </select>
                  <Icon name="cd" small />
                </span>
              </div>
              <div class="k-field" class:k-field--error={bad("threshold")}>
                <label class="k-label" for="{id}-threshold">{m.thresholdLabel()}</label>
                <input
                  class="k-input mono"
                  id="{id}-threshold"
                  inputmode="decimal"
                  autocomplete="off"
                  bind:value={values.threshold}
                  aria-invalid={bad("threshold")}
                  aria-describedby={bad("threshold") ? `${id}-threshold-msg` : undefined}
                />
                {#if bad("threshold")}{@render wrong("threshold", m.thresholdBad())}{/if}
              </div>
            {/if}
          </div>
          {#if values.kind === "threshold"}
            <p class="help">{m.exactNote()}</p>
          {/if}
        </div>
      </section>

      <section class="k-panel" aria-labelledby="{id}-schedule">
        <div class="k-panel-head"><h2 id="{id}-schedule">{m.scheduleTitle()}</h2></div>
        <div class="k-panel-body">
          <div class="al-grid">
            <div class="k-field" class:k-field--error={bad("every")}>
              <label class="k-label" for="{id}-every">{m.everyLabel()}</label>
              <input
                class="k-input"
                id="{id}-every"
                inputmode="numeric"
                autocomplete="off"
                bind:value={values.every}
                aria-invalid={bad("every")}
                aria-describedby={bad("every") ? `${id}-every-msg` : undefined}
              />
              {#if bad("every")}{@render wrong("every", m.everyBad())}{/if}
            </div>
          </div>
        </div>
      </section>

      <details class="k-panel al-more" bind:open={more}>
        <summary class="k-panel-head">
          <h2>{m.more()}</h2>
          {#if !saved && name}<span class="muted mono">{name}</span>{/if}
        </summary>
        <div class="k-panel-body al-stack">
          {#if !saved}
            <div class="k-field" class:k-field--error={bad("name") || nameTaken}>
              <label class="k-label" for="{id}-name">{m.nameLabel()}</label>
              <input
                class="k-input mono"
                id="{id}-name"
                maxlength="64"
                autocomplete="off"
                spellcheck="false"
                value={name}
                oninput={(e) => (typed = e.currentTarget.value)}
                aria-invalid={bad("name") || nameTaken}
                aria-describedby="{id}-name-help{bad('name') || nameTaken ? ` ${id}-name-msg` : ''}"
              />
              <p class="help" id="{id}-name-help">{m.nameHelp()}</p>
              {#if bad("name")}{@render wrong("name", m.nameBad())}
              {:else if nameTaken}{@render wrong("name", m.nameTaken())}{/if}
            </div>
          {/if}
          <div class="al-grid">
            <div class="k-field" class:k-field--error={bad("hold")}>
              <label class="k-label" for="{id}-hold">{m.holdLabel()}</label>
              <input
                class="k-input"
                id="{id}-hold"
                inputmode="decimal"
                autocomplete="off"
                bind:value={values.hold}
                aria-invalid={bad("hold")}
                aria-describedby="{id}-hold-help{bad('hold') ? ` ${id}-hold-msg` : ''}"
              />
              <p class="help" id="{id}-hold-help">{m.holdHelp()}</p>
              {#if bad("hold")}{@render wrong("hold", m.holdBad())}{/if}
            </div>
            {#if values.kind === "threshold"}
              <div class="k-field">
                <label class="k-label" for="{id}-nodata">{m.noDataLabel()}</label>
                <span class="k-select-wrap">
                  <select
                    class="k-select"
                    id="{id}-nodata"
                    bind:value={values.onNoData}
                    aria-describedby="{id}-nodata-help"
                  >
                    <option value="no_data">{m.noDataStays()}</option>
                    <option value="ok">{m.noDataOk()}</option>
                    <option value="triggered">{m.noDataTriggered()}</option>
                  </select>
                  <Icon name="cd" small />
                </span>
                <p class="help" id="{id}-nodata-help">{m.noDataHelp()}</p>
              </div>
            {/if}
          </div>
          {#if saved}
            <div class="k-field">
              <label class="k-label" for="{id}-note">{m.noteLabel()}</label>
              <input class="k-input" id="{id}-note" maxlength="500" autocomplete="off" bind:value={note} />
            </div>
          {/if}
        </div>
      </details>
    </div>

    <aside class="k-panel al-sum" aria-labelledby="{id}-sum">
      <div class="k-panel-head"><h2 id="{id}-sum">{m.summaryTitle()}</h2></div>
      <div class="k-panel-body al-text">
        <p>{condition ? conditionText(condition) : m.summaryNoCondition()}</p>
        {#if every !== undefined && hold !== undefined}<p>{d.factSchedule()}: {everyText(every)}</p>
          <p>{d.factHold()}: {holdText(hold)}</p>{/if}
        {#if condition?.type === "threshold"}<p>{d.factNoData()}: {noDataText(values.onNoData)}</p>{/if}
        <p>{m.runAsBody()}</p>
        {#if shown}<Cost {ws} compute={shown.compute} {every} />{/if}
      </div>
    </aside>

    <div class="al-stack al-end">
      {#if refused.length > 0}
        <div class="k-callout k-callout--err al-text" role="alert">
          {#each refused as problem, i (i)}<p>{m.otherProblem({ problem })}</p>{/each}
        </div>
      {:else if error && !(queryMoved && !chosen.isError) && !nameTaken}
        <ErrorState {error} />
      {/if}
      <div class="row">
        {@render cancel()}
        <button class="k-btn k-btn--primary" type="submit" disabled={busy}>{saved ? m.save() : m.create()}</button>
      </div>
    </div>
  </fieldset>
</form>
