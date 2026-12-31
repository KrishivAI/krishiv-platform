<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A dbt task's own fields: the project, what dbt does with it, and where it writes what the project does not place. -->
<script lang="ts">
  import { DBT_COMMANDS, MAX_DBT_THREADS, takesFullRefresh, type DbtValues } from "#lib/jobs/form.ts";
  import * as d from "#lib/i18n/gen/jobs-dbt.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    id,
    dbt,
    problem,
    onchange,
  }: {
    id: string;
    dbt: Readonly<DbtValues>;
    /** The problem of a field, by the server's name of it. */
    problem: (field: string) => string | undefined;
    onchange: (change: Partial<DbtValues>) => void;
  } = $props();

  // A saved command this page does not know stays choosable.
  const commands = $derived([...new Set<string>([...DBT_COMMANDS, dbt.command])]);
  const threads = $derived([...new Set([...Array.from({ length: MAX_DBT_THREADS }, (_, i) => i + 1), dbt.threads])]);
  const described = (field: string, help: boolean) =>
    [problem(field) ? `${id}-${field}-e` : "", help ? `${id}-${field}-h` : ""].filter(Boolean).join(" ") || undefined;
</script>

{#snippet text(field: Exclude<keyof DbtValues, "full_refresh" | "threads">, label: string, help: string)}
  <div class="k-field" class:k-field--error={problem(field)}>
    <label for="{id}-{field}">{label}</label>
    <input
      id="{id}-{field}"
      class="k-input mono"
      bind:value={() => dbt[field], (value) => onchange({ [field]: value })}
      autocomplete="off"
      spellcheck="false"
      aria-invalid={problem(field) ? "true" : undefined}
      aria-describedby={described(field, help !== "")}
    />
    {#if help}<p class="help" id="{id}-{field}-h">{help}</p>{/if}
    {#if problem(field)}<p class="k-field-msg" id="{id}-{field}-e">{problem(field)}</p>{/if}
  </div>
{/snippet}

{@render text("project", d.formDbtProject(), d.formDbtProjectHelp())}
<div class="jb-grid">
  <div class="k-field" class:k-field--error={problem("command")}>
    <label for="{id}-command">{d.formDbtCommand()}</label>
    <span class="k-select-wrap">
      <select
        id="{id}-command"
        class="k-select"
        bind:value={() => dbt.command, (command) => onchange({ command })}
        aria-invalid={problem("command") ? "true" : undefined}
        aria-describedby={described("command", false)}
      >
        {#each commands as c (c)}<option value={c}>{c}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    {#if problem("command")}<p class="k-field-msg" id="{id}-command-e">{problem("command")}</p>{/if}
  </div>
  <div class="k-field" class:k-field--error={problem("threads")}>
    <label for="{id}-threads">{d.formDbtThreads()}</label>
    <span class="k-select-wrap">
      <select
        id="{id}-threads"
        class="k-select"
        bind:value={() => dbt.threads, (threads) => onchange({ threads })}
        aria-invalid={problem("threads") ? "true" : undefined}
        aria-describedby={described("threads", true)}
      >
        {#each threads as n (n)}<option value={n}>{n}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    <p class="help" id="{id}-threads-h">{d.formDbtThreadsHelp()}</p>
    {#if problem("threads")}<p class="k-field-msg" id="{id}-threads-e">{problem("threads")}</p>{/if}
  </div>
  {@render text("select", d.formDbtSelect(), d.formDbtSelectHelp())}
  {@render text("exclude", d.formDbtExclude(), "")}
  {@render text("target_catalog", d.formDbtCatalog(), d.formDbtCatalogHelp())}
  {@render text("target_schema", d.formDbtSchema(), d.formDbtSchemaHelp())}
</div>
{#if takesFullRefresh(dbt.command)}
  <div class="k-field" class:k-field--error={problem("full_refresh")}>
    <label class="k-check">
      <input
        type="checkbox"
        bind:checked={() => dbt.full_refresh, (full_refresh) => onchange({ full_refresh })}
        aria-invalid={problem("full_refresh") ? "true" : undefined}
        aria-describedby={described("full_refresh", false)}
      />
      <span>{d.formDbtFullRefresh()}</span>
    </label>
    {#if problem("full_refresh")}<p class="k-field-msg" id="{id}-full_refresh-e">{problem("full_refresh")}</p>{/if}
  </div>
{/if}
<div class="k-field" class:k-field--error={problem("vars")}>
  <label for="{id}-vars">{d.formDbtVars()}</label>
  <textarea
    id="{id}-vars"
    class="k-textarea mono"
    rows="3"
    spellcheck="false"
    placeholder={'{"day": "{{ day }}"}'}
    bind:value={() => dbt.vars, (vars) => onchange({ vars })}
    aria-invalid={problem("vars") ? "true" : undefined}
    aria-describedby={described("vars", true)}></textarea>
  <p class="help" id="{id}-vars-h">{d.formDbtVarsHelp()}</p>
  {#if problem("vars")}<p class="k-field-msg" id="{id}-vars-e">{problem("vars")}</p>{/if}
</div>
