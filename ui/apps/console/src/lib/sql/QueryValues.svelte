<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The values a query's `:name` parameters run with, one field each over the editor. -->
<script lang="ts">
  import type { QueryParameter } from "#lib/alerts/query.ts";
  import * as m from "#lib/i18n/gen/query_values.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { QueryValues } from "./query-values.svelte.ts";

  let { values, shown }: { values: QueryValues; /** The parameters the text reads. */ shown: QueryParameter[] } =
    $props();
</script>

<div class="sqlx-tagrow" role="group" aria-label={m.label()}>
  {#each shown as p (p.name)}
    {@const id = `sqlx-value-${p.name}`}
    {@const problem = values.asked ? values.problem(p) : undefined}
    {@const at = {
      id,
      class: "k-input",
      "aria-invalid": problem ? ("true" as const) : undefined,
      "aria-describedby": problem ? `${id}-e` : undefined,
    }}
    <div class="sqlx-value">
      <label for={id}>{p.name}</label>
      {#if p.type === "boolean"}
        <span class="k-select-wrap">
          <select
            {...at}
            class="k-select"
            bind:value={() => values.text(p) ?? "", (v) => (values.typed[`:${p.name}`] = v)}
          >
            {#if values.text(p) === undefined}<option value="">{m.choose()}</option>{/if}
            <option value="true">true</option>
            <option value="false">false</option>
          </select>
          <Icon name="cd" small />
        </span>
      {:else}
        <input
          {...at}
          type={p.type === "date" ? "date" : "text"}
          inputmode={p.type === "long" ? "numeric" : p.type === "double" ? "decimal" : undefined}
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          bind:value={
            () => values.typed[`:${p.name}`] ?? p.default ?? "",
            (v) => {
              values.typed[`:${p.name}`] = v;
            }
          }
        />
      {/if}
      {#if problem}<span id="{id}-e" class="bad">{problem}</span>{/if}
    </div>
  {/each}
</div>
