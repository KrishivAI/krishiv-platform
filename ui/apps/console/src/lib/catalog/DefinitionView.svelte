<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Definition tab of a view (its SQL, in each dialect it is written in) and of a function (what goes in, what
     comes out, its code). What the person may not read is not there: one line says which access shows it. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as d from "#lib/i18n/gen/object.ts";
  import Facts from "#lib/ui/Facts.svelte";
  import CodePanel from "./CodePanel.svelte";
  import { bodyOf, dialectsOf, languageOf, securityOf, signatureOf } from "./definition.ts";

  let { kind, details }: { kind: string; details: Record<string, unknown> | undefined } = $props();

  const LANGUAGES: Record<string, string> = { sql: "SQL", python: "Python", spark: "Spark" };
  const named = (id: string) => (Object.hasOwn(LANGUAGES, id) ? (LANGUAGES[id] ?? id) : id);

  const isFunction = $derived(kind === "function");
  const security = $derived(securityOf(details));
  const dialects = $derived(isFunction ? undefined : dialectsOf(details));
  const signature = $derived(isFunction ? signatureOf(details) : undefined);
  const body = $derived(isFunction ? bodyOf(details) : undefined);
  const language = $derived(isFunction ? languageOf(details) : undefined);
  const facts = $derived([
    ...(language === undefined ? [] : [{ label: d.defLanguage(), value: named(language) }]),
    ...(signature?.returns === undefined ? [] : [{ label: d.defReturns(), value: signature.returns }]),
    ...(security === undefined
      ? []
      : [
          {
            label: d.defRunsAs(),
            value: security === "definer" ? d.defRunsAsOwner() : d.defRunsAsReader(),
            help: security === "definer" ? d.defRunsAsOwnerHelp() : d.defRunsAsReaderHelp(),
          },
        ]),
  ]);
</script>

{#snippet note(text: string)}
  <div class="k-panel">
    <p class="k-panel-body">{text}</p>
  </div>
{/snippet}

<div class="def">
  {#if facts.length > 0}<Facts items={facts} />{/if}
  {#if isFunction}
    {#if signature}
      <section class="k-panel" class:k-panel--flush={signature.inputs.length > 0} aria-labelledby="def-inputs">
        <div class="k-panel-head"><h2 id="def-inputs">{d.defInputs()}</h2></div>
        <div class="k-panel-body">
          {#if signature.inputs.length > 0}
            <div class="k-grid-wrap">
              <table class="k-grid k-grid--rows" aria-labelledby="def-inputs">
                <thead><tr><th>{m.colName()}</th><th>{m.colType()}</th></tr></thead>
                <tbody>
                  {#each signature.inputs as input, at (at)}
                    <tr><td class="lead">{input.name}</td><td><code>{input.type}</code></td></tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {:else if signature.other}
            <pre><code>{signature.other}</code></pre>
          {:else}
            <p>{d.defNoInputs()}</p>
          {/if}
        </div>
      </section>
      {#if signature.other && signature.inputs.length > 0}
        <CodePanel title={d.defSignature()} code={signature.other} />
      {/if}
    {:else}
      {@render note(d.defNeedsRun())}
    {/if}
    {#if body !== undefined}
      <CodePanel title={d.defCode()} code={body} />
    {:else if signature}
      {@render note(d.defNeedsManage())}
    {/if}
  {:else if dialects}
    {#each dialects as dialect (dialect.name)}
      <CodePanel
        title={dialects.length === 1 && dialect.name === "spark"
          ? d.defSql()
          : d.defSqlIn({ dialect: named(dialect.name) })}
        code={dialect.sql}
      />
    {:else}
      {@render note(d.defNoSql())}
    {/each}
  {:else}
    {@render note(d.defNeedsRead())}
  {/if}
</div>

<style>
  .def {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-4);
  }
  p,
  pre {
    margin: 0;
    overflow-wrap: anywhere;
  }
  pre {
    white-space: pre-wrap;
  }
</style>
