<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The settings of the whole dashboard: new panels, its title, compute, time range and refresh, and its filters. -->
<script lang="ts">
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { boardCompute, boardRunsOn } from "#lib/computes/only.ts";
  import OnlyCompute from "#lib/computes/OnlyCompute.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { PRESETS } from "./choices.ts";
  import { variablePlaces, type Dashboard, type Refresh, type Variable } from "./document.ts";
  import type { SavedQuerySummary } from "./edit-queries.ts";
  import { addVariable, MAX_PANELS, MAX_VARIABLES, patchVariable, removeVariable, type Raw } from "./edit.ts";
  import { rangeText } from "./text.ts";

  let {
    doc,
    d,
    computes,
    queries,
    change,
    addPanel,
    addText,
  }: {
    doc: Raw;
    /** The same document, read. */
    d: Dashboard;
    /** Names of the computes that this person can use. */
    computes: readonly string[];
    queries: readonly SavedQuerySummary[] | undefined;
    /** Changes with the same key in a row are undone together. */
    change: (next: Raw, key?: string) => void;
    addPanel: () => void;
    addText: () => void;
  } = $props();

  const uid = $props.id();
  const withNow = (all: readonly string[], now: string | null) => (now && !all.includes(now) ? [now, ...all] : all);
  const RANGES = ["last_15m", ...PRESETS, "last_90d", "last_365d"];
  const REFRESH: readonly [Refresh, () => string][] = [
    ["off", e.refreshOff],
    ["one_minute", e.refresh1],
    ["five_minutes", e.refresh5],
    ["fifteen_minutes", e.refresh15],
    ["one_hour", e.refresh60],
  ];
  const KINDS: readonly [Variable["kind"]["type"], () => string, Raw][] = [
    ["text", e.kindText, { type: "text" }],
    ["list", e.kindList, { type: "list", values: [] }],
    ["query", e.kindQuery, { type: "query", saved_query: "" }],
  ];
  const kindOf = (type: string): Raw => KINDS.find(([k]) => k === type)?.[2] ?? { type: "text" };
  // A filter this console cannot offer is not shown but stays stored, so a row edits the stored entry it shows.
  const places = $derived(variablePlaces(doc));
  const at = (i: number): number => places[i] ?? -1;
  const lines = (text: string) => [...new Set(text.split("\n").map((s) => s.trim()))].filter((s) => s !== "");
</script>

{#snippet choice(
  label: string,
  key: string,
  now: string,
  options: readonly (readonly [string, string])[],
  set: (v: string) => void,
)}
  <div class="k-field">
    <label class="k-label" for="{uid}-{key}">{label}</label>
    <span class="k-select-wrap">
      <select class="k-select" id="{uid}-{key}" value={now} onchange={(event) => set(event.currentTarget.value)}>
        {#each options as [value, text] (value)}<option {value}>{text}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
{/snippet}

<header class="de-head"><h2>{e.settings()}</h2></header>
<div class="de-body">
  <div class="de-add">
    <button type="button" class="k-btn" id="add-panel" disabled={d.panels.length >= MAX_PANELS} onclick={addPanel}>
      <Icon name="plus" small />{e.addPanel()}
    </button>
    <button type="button" class="k-btn" disabled={d.panels.length >= MAX_PANELS} onclick={addText}>
      {e.addText()}
    </button>
  </div>

  <div class="k-field">
    <label class="k-label" for="board-title">{e.titleLabel()}</label>
    <input
      class="k-input"
      id="board-title"
      value={d.title}
      oninput={(event) => change({ ...doc, title: event.currentTarget.value }, "title")}
    />
  </div>
  {#if computes.length === 1 && computes[0] !== undefined}
    {@const only = computes[0]}
    {@const here = boardRunsOn(d.compute, only)}
    <OnlyCompute
      id="{uid}-compute"
      label={e.computeLabel()}
      text={here ? only : (d.compute ?? e.computeDefault())}
      move={here ? undefined : { name: only, onmove: () => change({ ...doc, compute: boardCompute(only) }) }}
    />
  {:else}
    {@render choice(
      e.computeLabel(),
      "compute",
      d.compute ?? "",
      [["", e.computeDefault()], ...withNow(computes, d.compute).map((name) => [name, name] as const)],
      (name) => change({ ...doc, compute: name || null }),
    )}
  {/if}
  {@render choice(
    e.rangeLabel(),
    "range",
    d.time_range ?? "",
    [["", e.rangeNone()], ...withNow(RANGES, d.time_range).map((r) => [r, rangeText(r, locale())] as const)],
    (range) => change({ ...doc, time_range: range || null }),
  )}
  {@render choice(
    e.refreshLabel(),
    "refresh",
    d.refresh,
    REFRESH.map(([value, text]) => [value, text()] as const),
    (refresh) => change({ ...doc, refresh }),
  )}

  <section class="de-filters" aria-labelledby="{uid}-filters">
    <h3 id="{uid}-filters">{e.filtersTitle()}</h3>
    <p class="help">{e.filtersHelp()}</p>
    {#each d.variables as v, i (i)}
      {@const name = v.name || "name"}
      <fieldset class="de-filter">
        <legend>{v.label || e.filterNumber({ n: i + 1 })}</legend>
        <div class="k-field">
          <label class="k-label" for="filter-{i}">{e.filterName()}</label>
          <input
            class="k-input mono"
            id="filter-{i}"
            aria-describedby="{uid}-name-{i}"
            value={v.name}
            spellcheck="false"
            oninput={(event) => change(patchVariable(doc, at(i), { name: event.currentTarget.value }), `name ${i}`)}
          />
          <span class="help" id="{uid}-name-{i}">{e.filterNameHelp({ name })}</span>
        </div>
        <div class="k-field">
          <label class="k-label" for="{uid}-label-{i}">{e.filterLabel()}</label>
          <input
            class="k-input"
            id="{uid}-label-{i}"
            value={v.label}
            oninput={(event) => change(patchVariable(doc, at(i), { label: event.currentTarget.value }), `label ${i}`)}
          />
        </div>
        {@render choice(
          e.kindLabel(),
          `kind-${i}`,
          v.kind.type,
          KINDS.map(([type, text]) => [type, text()] as const),
          (type) => change(patchVariable(doc, at(i), { kind: kindOf(type) })),
        )}
        {#if v.kind.type === "list"}
          <div class="k-field">
            <label class="k-label" for="{uid}-values-{i}">{e.valuesLabel()}</label>
            <textarea
              class="k-textarea"
              id="{uid}-values-{i}"
              rows="4"
              aria-describedby="{uid}-values-help-{i}"
              value={v.kind.values.join("\n")}
              onchange={(event) =>
                change(patchVariable(doc, at(i), { kind: { type: "list", values: lines(event.currentTarget.value) } }))}
            ></textarea>
            <span class="help" id="{uid}-values-help-{i}">{e.valuesHelp()}</span>
          </div>
        {:else if v.kind.type === "query"}
          {@const now = v.kind.saved_query}
          {@render choice(
            e.filterQuery(),
            `query-${i}`,
            now,
            [
              ...(now === "" ? [["", e.chooseQuery()] as const] : []),
              ...(now !== "" && !queries?.some((q) => q.name === now) ? [[now, now] as const] : []),
              ...(queries ?? []).map((q) => [q.name, q.title || q.name] as const),
            ],
            (saved_query) => change(patchVariable(doc, at(i), { kind: { type: "query", saved_query } })),
          )}
        {/if}
        <div class="k-field">
          <label class="k-label" for="{uid}-default-{i}">{e.defaultLabel()}</label>
          <input
            class="k-input"
            id="{uid}-default-{i}"
            aria-describedby="{uid}-default-help-{i}"
            value={v.default ?? ""}
            oninput={(event) =>
              change(patchVariable(doc, at(i), { default: event.currentTarget.value || null }), `default ${i}`)}
          />
          <span class="help" id="{uid}-default-help-{i}">{e.defaultHelp()}</span>
        </div>
        <div>
          <button type="button" class="k-btn k-btn--sm" onclick={() => change(removeVariable(doc, at(i)))}>
            {e.removeFilter()}
          </button>
        </div>
      </fieldset>
    {/each}
    <div>
      <button
        type="button"
        class="k-btn k-btn--sm"
        disabled={d.variables.length >= MAX_VARIABLES}
        onclick={() => change(addVariable(doc))}
      >
        <Icon name="plus" small />{e.addFilter()}
      </button>
    </div>
  </section>
</div>
