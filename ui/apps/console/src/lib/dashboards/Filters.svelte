<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The variables of a dashboard, in one row above its panels. Every choice is the page's to keep (it holds them in
     the address); a text is sent when it is committed, not on each key. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { Choices } from "./choices.ts";
  import type { Dashboard, Variable } from "./document.ts";

  let {
    d,
    choices,
    choose,
    id,
    hidden,
  }: {
    d: Dashboard;
    choices: Choices;
    choose: (c: Choices) => void;
    /** What the page's "Filters" button opens on a phone. */
    id: string;
    hidden: boolean;
  } = $props();

  const valueOf = (v: Variable) => choices.variables[v.name] ?? v.default ?? "";
  function set(v: Variable, value: string) {
    const variables = { ...choices.variables };
    // An empty list or query choice means "all": the variable is left out of the run.
    if (value === "" && v.kind.type !== "text") delete variables[v.name];
    else variables[v.name] = value;
    choose({ ...choices, variables });
  }
</script>

{#if d.variables.length > 0}
  <div class="db-filters" {id} {hidden} role="group" aria-label={m.choicesLabel()}>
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
{/if}
