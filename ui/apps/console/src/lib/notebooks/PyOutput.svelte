<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A Python cell's output: its run state, streams, results as plain text,
     errors with their traceback, tables, PNG images, Markdown (`render.ts` picks the form), the count of messages lost
     while the page was away, lines that are not stored (a later run took the cell's stored output), an output too
     large to keep, results of an earlier version of the cell (greyed), and outputs stored in the file (`note`). -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { CellOutput, OutputItem } from "#lib/notebooks/outputs.ts";
  import { plainTraceback } from "#lib/notebooks/outputs.ts";
  import type { CellRun } from "#lib/notebooks/pykernel.svelte.ts";
  import Markdown from "#lib/notebooks/Markdown.svelte";
  import { rendering } from "#lib/notebooks/render.ts";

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

  const runText = $derived.by(() => {
    switch (run?.state) {
      case "waiting":
        return m.cellWaiting();
      case "running":
        return m.running();
      case "ok":
        return m.cellDone();
      case "error":
        return m.failed();
      case "aborted":
        return m.cellAborted();
      case "unknown":
        return m.cellUnknown();
      default:
        return undefined;
    }
  });

  const show = (i: Extract<OutputItem, { type: "data" }>) => rendering(i.data, i.meta, m.imageOutput());
  const notStoredAt = $derived(out?.items.findIndex((i) => i.notStored) ?? -1);
</script>

{#if runText || (out && (out.items.length > 0 || out.lost > 0 || out.lostSome || out.tooLarge))}
  <div class="nb-out" class:is-earlier={earlier} aria-live="polite" aria-label={label} role="region">
    {#if runText}
      <p class="nb-status" class:is-err={run?.state === "error"}>{runText}</p>
    {/if}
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
          <pre class="nb-text is-err">{item.traceback.length > 0
              ? plainTraceback(item.traceback)
              : `${item.ename}: ${item.evalue}`}</pre>
        {:else}
          {@const r = show(item)}
          {#if r.kind === "table"}
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="k-grid-wrap nb-grid" tabindex="0" role="region" aria-label={label}>
              <table class="k-grid">
                <thead>
                  <tr>
                    {#each r.columns as col, ci (ci)}<th scope="col">{col}</th>{/each}
                  </tr>
                </thead>
                <tbody>
                  {#each r.rows as row, ri (ri)}
                    <tr>
                      {#each row as v, ci (ci)}<td class:nb-null={v === null}>{v ?? m.nullValue()}</td>{/each}
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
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
