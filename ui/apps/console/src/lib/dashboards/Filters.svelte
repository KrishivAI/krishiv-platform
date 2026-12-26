<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The time range and the variables of a dashboard, in one row above its panels. Every choice is the page's to keep
     (it holds them in the address); a text is sent when it is committed, not on each key. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { instantOf, localOf, offeredRanges, readRange, type Choices } from "./choices.ts";
  import type { Dashboard, Variable } from "./document.ts";
  import { rangeText } from "./text.ts";

  let { d, choices, choose }: { d: Dashboard; choices: Choices; choose: (c: Choices) => void } = $props();

  const range = $derived(choices.range ?? d.time_range);
  const offered = $derived(offeredRanges(d.time_range));
  const own = $derived(range !== null && !offered.includes(range) ? readRange(range) : null);
  let open = $state(false);
  let from = $state("");
  let to = $state("");
  const ends = $derived({ from: instantOf(from), to: instantOf(to) });
  const bad = $derived(ends.from !== null && ends.to !== null && Date.parse(ends.from) >= Date.parse(ends.to));

  function custom() {
    if (own && "from" in own) {
      from = localOf(own.from);
      to = localOf(own.to);
    }
    open = !open;
  }
  function apply(e: SubmitEvent) {
    e.preventDefault();
    if (bad || ends.from === null || ends.to === null) return;
    open = false;
    choose({ ...choices, range: `${ends.from}/${ends.to}` });
  }
  function preset(r: string) {
    open = false;
    choose({ ...choices, range: r });
  }

  const picked = $derived(open || own !== null ? "custom" : (range ?? ""));
  function pick(r: string) {
    if (r !== "custom") preset(r);
    else if (!open) custom();
  }

  const valueOf = (v: Variable) => choices.variables[v.name] ?? v.default ?? "";
  function set(v: Variable, value: string) {
    const variables = { ...choices.variables };
    // An empty list or query choice means "all": the variable is left out of the run.
    if (value === "" && v.kind.type !== "text") delete variables[v.name];
    else variables[v.name] = value;
    choose({ ...choices, variables });
  }
</script>

{#if d.time_range !== null || d.variables.length > 0}
  <div class="db-filters" role="group" aria-label={m.choicesLabel()}>
    {#if d.time_range !== null}
      <div class="k-seg db-ranges" role="group" aria-label={m.rangeLabel()}>
        {#each offered as r (r)}
          <button type="button" aria-pressed={!open && range === r} onclick={() => preset(r)}>
            {rangeText(r, locale())}
          </button>
        {/each}
        <button type="button" aria-pressed={open || own !== null} aria-expanded={open} onclick={custom}>
          {own && range ? rangeText(range, locale()) : m.custom()}
        </button>
      </div>
      <!-- The same choice as one list: the buttons do not fit a phone. Only one of the two is shown. -->
      <label class="db-chip db-range-pick">
        <span class="sr-only">{m.rangeLabel()}</span>
        <span class="k-select-wrap">
          <select class="k-select" value={picked} onchange={(e) => pick(e.currentTarget.value)}>
            {#each offered as r (r)}<option value={r}>{rangeText(r, locale())}</option>{/each}
            <option value="custom">{own && range ? rangeText(range, locale()) : m.custom()}</option>
          </select>
          <Icon name="cd" small />
        </span>
      </label>
    {/if}
    {#each d.variables as v (v.name)}
      <label class="db-chip">
        <span>{v.label}</span>
        {#if v.kind.type === "list"}
          <span class="k-select-wrap">
            <select class="k-select" value={valueOf(v)} onchange={(e) => set(v, e.currentTarget.value)}>
              {#if v.default === null}<option value="">{m.all()}</option>{/if}
              {#each v.kind.values as value (value)}<option {value}>{value}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {:else}
          <input
            class="k-input"
            type="text"
            value={valueOf(v)}
            placeholder={v.kind.type === "query" ? m.all() : undefined}
            onchange={(e) => set(v, e.currentTarget.value)}
          />
        {/if}
      </label>
    {/each}
  </div>
  {#if open}
    <form class="db-custom" onsubmit={apply}>
      <label class="db-chip">
        <span>{m.from()}</span><input class="k-input" type="datetime-local" bind:value={from} />
      </label>
      <label class="db-chip">
        <span>{m.to()}</span><input class="k-input" type="datetime-local" bind:value={to} />
      </label>
      <button class="k-btn" disabled={bad || ends.from === null || ends.to === null}>{m.apply()}</button>
      {#if bad}<p class="db-bad" role="alert">{m.badRange()}</p>{/if}
    </form>
  {/if}
{/if}
