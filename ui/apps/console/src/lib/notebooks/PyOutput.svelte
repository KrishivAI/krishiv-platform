<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A Python cell's output: streams, results as plain text, an error in one line with its traceback folded, tables, PNG
     images, Markdown (`render.ts` picks the form), the count of messages lost while the page was away, lines that are
     not stored (a later run took the cell's stored output), an output too large to keep, results of an earlier version
     of the cell (greyed), and outputs stored in the file (`note`). How the run goes stands in the cell's own line. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { CellOutput, OutputItem } from "#lib/notebooks/outputs.ts";
  import { plainTraceback } from "#lib/notebooks/outputs.ts";
  import type { CellRun } from "#lib/notebooks/pykernel.svelte.ts";
  import Markdown from "#lib/notebooks/Markdown.svelte";
  import CellTable from "#lib/notebooks/CellTable.svelte";
  import { INTERRUPTED, pyError } from "#lib/notebooks/py-error.ts";
  import { rendering } from "#lib/notebooks/render.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    out,
    run,
    label,
    earlier = false,
    note,
  }: {
    out: CellOutput | undefined;
    run: CellRun | undefined;
    label: string;
    /** The output ran another version of the cell's source. */
    earlier?: boolean;
    /** A line above the outputs saying where they come from. */
    note?: string;
  } = $props();

  // The suggested name is code; the words around it are the message's.
  const tipParts = (name: string) => {
    const said = m.errorTip({ name });
    const at = said.indexOf(name);
    return at < 0 ? { before: said, after: "" } : { before: said.slice(0, at), after: said.slice(at + name.length) };
  };
  const show = (i: Extract<OutputItem, { type: "data" }>) => rendering(i.data, i.meta, m.imageOutput());
  const notStoredAt = $derived(out?.items.findIndex((i) => i.notStored) ?? -1);
</script>

{#if run?.state === "unknown" || (out && (out.items.length > 0 || out.lost > 0 || out.lostSome || out.tooLarge))}
  <div class="nb-out" class:is-earlier={earlier} aria-label={label} role="region">
    {#if run?.state === "unknown"}<p class="nb-quiet">{m.cellUnknown()}</p>{/if}
    {#if note}<p class="nb-quiet nb-from">{note}</p>{/if}
    {#if earlier}<p class="nb-quiet nb-earlier">{m.earlierVersion()}</p>{/if}
    {#if out?.tooLarge}<p class="k-callout k-callout--warn nb-lost">{m.outputTooLarge()}</p>{/if}
    {#if out && out.lost > 0}
      <p class="k-callout k-callout--warn nb-lost">{m.outputLost({ n: out.lost.toLocaleString(locale()) })}</p>
    {:else if out?.lostSome}
      <p class="k-callout k-callout--warn nb-lost">{m.outputLostSome()}</p>
    {/if}
    {#each out?.items ?? [] as item, i (i)}
      {#if i === notStoredAt}<p class="nb-quiet nb-notstored">{m.notStored()}</p>{/if}
      <div class="nb-item" class:is-notstored={item.notStored}>
        {#if item.type === "stream"}
          <pre class="nb-text" class:is-stderr={item.name === "stderr"}>{item.text}</pre>
        {:else if item.type === "error"}
          <!-- A run the person stopped is no error: the cell's line says "stopped". -->
          {#if item.ename !== INTERRUPTED}
            {@const e = pyError(item)}
            <div class="k-error" role="group" aria-label={e.title}>
              <Icon name="err" />
              <h2>{e.title}</h2>
              {#if e.line !== undefined || e.tip}
                <p>
                  {#if e.line !== undefined}{m.errorLine({ line: String(e.line) })}{/if}
                  {#if e.tip}{@const tip = tipParts(e.tip)}{tip.before}<code>{e.tip}</code>{tip.after}{/if}
                </p>
              {/if}
              {#if item.traceback.length > 0}
                <details>
                  <summary>{m.errorFull()}</summary>
                  <pre class="nb-text">{plainTraceback(item.traceback)}</pre>
                </details>
              {/if}
            </div>
          {/if}
        {:else}
          {@const r = show(item)}
          {#if r.kind === "table"}
            <CellTable columns={r.columns} types={r.types} rows={r.rows} {label} />
            {#if r.total > r.rows.length}
              <p class="nb-quiet">
                {m.rowsShown({
                  shown: r.rows.length.toLocaleString(locale()),
                  total: r.total.toLocaleString(locale()),
                })}
              </p>
            {/if}
          {:else if r.kind === "image"}
            <img class="nb-img" src={r.src} alt={r.alt} width={r.width} height={r.height} />
          {:else if r.kind === "markdown"}
            <Markdown blocks={r.blocks} />
          {:else if r.kind === "text"}
            <pre class="nb-text">{r.text}</pre>
          {:else if r.kind === "script"}
            <p class="nb-quiet">{m.scriptOutput()}</p>
          {:else}
            <p class="nb-quiet">{m.noTextForm()}</p>
          {/if}
        {/if}
      </div>
    {/each}
  </div>
{/if}
