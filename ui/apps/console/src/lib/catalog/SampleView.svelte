<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An object's Sample tab: `SELECT * FROM <name> LIMIT 100` on the person's current compute (the frame's
     picker), never run on opening. A line before the button says which compute runs it, and that a stopped one
     starts. This server has no estimate of a plan's cost yet, so the line names none.
     The rows are the first result page, at most 100, in a plain grid: no virtual scroll and none of the SQL
     editor's messages (the page's size budget). -->
<script lang="ts">
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { pickCompute, storedChoice } from "#lib/computes/ComputePicker.svelte";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import { cancelStatement, resultQuery, runStatement, statementQuery } from "#lib/sql/queries.ts";
  import { isTerminal } from "#lib/sql/statement.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { cellText, sampleText } from "./sample.ts";

  let {
    ws,
    parts,
    runId = $bindable(),
    first,
  }: {
    ws: string;
    parts: string[];
    /** The statement this shows, kept by the page: the Overview and this tab show one run, paid for once. */
    runId?: string;
    /** Show only this many rows, and not the statement's text. */
    first?: number;
  } = $props();

  const text = $derived(sampleText(parts));
  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const stopped = $derived(compute !== null && compute.state !== "running");

  let runError = $state<unknown>();
  let starting = $state(false);
  const run = createQuery(() => statementQuery(ws, runId));
  const s = $derived(run.data);
  const done = $derived(s?.state === "succeeded");
  const result = createInfiniteQuery(() => resultQuery(ws, runId ?? "", done));

  async function sample(): Promise<void> {
    if (!compute || starting) return;
    starting = true;
    runError = undefined;
    try {
      runId = (await runStatement(ws, text, compute.name)).id;
    } catch (e) {
      runError = e;
    } finally {
      starting = false;
    }
  }

  async function cancel(): Promise<void> {
    if (runId) await cancelStatement(ws, runId).catch(() => undefined);
    await run.refetch();
  }

  const busy = $derived(starting || (runId !== undefined && !isTerminal(s?.state)));
  const page = $derived(result.data?.pages[0]);
  const credits = $derived(s?.credits == null ? null : Number(s.credits.toPrecision(s.credits < 1 ? 2 : 3)));
</script>

<div class="s-wrap">
  {#if first === undefined}<pre class="s-text"><code>{text}</code></pre>{/if}

  {#if usable.isPending || wsDefault.isPending}
    <Loading />
  {:else if usable.isError}
    <ErrorState read error={usable.error} onRetry={() => usable.refetch()} />
  {:else if compute === null}
    <Empty title={m.sampleNoCompute()} body={m.sampleNoComputeBody()} icon="db" />
  {:else}
    <p class="s-cost" aria-live="polite">
      {#if stopped}
        {m.sampleStopped({ compute: compute.name })}
      {:else}
        {m.sampleNoEstimate({ compute: compute.name })}
      {/if}
    </p>
    <div class="s-actions">
      {#if busy}
        <button class="k-btn" type="button" onclick={cancel} disabled={!runId}>{m.sampleCancel()}</button>
        <span role="status">{stopped ? m.sampleStarting({ compute: compute.name }) : m.sampleRunning()}</span>
      {:else}
        <button class="k-btn" type="button" onclick={sample}>
          {stopped ? m.sampleStartRun({ compute: compute.name }) : runId ? m.sampleAgain() : m.sampleRun()}
        </button>
      {/if}
    </div>

    {#if runError}
      <ErrorState error={runError} onRetry={sample} />
    {:else if run.isError}
      <ErrorState read error={run.error} onRetry={() => run.refetch()} />
    {:else if s?.state === "failed"}
      <p class="s-failed" role="alert">{s.error?.message ?? m.sampleFailed()}</p>
    {:else if s?.state === "cancelled"}
      <p role="status">{m.sampleCancelled()}</p>
    {:else if done}
      {#if result.isPending}
        <Loading />
      {:else if result.isError}
        <ErrorState read error={result.error} onRetry={() => result.refetch()} />
      {:else if page}
        <p class="s-meta">
          {[
            first !== undefined && page.rows.length > first
              ? m.sampleFirst({ count: first })
              : m.sampleRows({ count: page.rows.length }),
            credits === null ? null : m.sampleCost({ count: credits }),
          ]
            .filter(Boolean)
            .join(" · ")}
        </p>
        {#if page.rows.length === 0}
          <Empty title={m.sampleEmpty()} body="" icon="db" />
        {:else}
          <div class="s-scroll">
            <table class="k-grid" aria-label={m.tabSample()}>
              <thead>
                <tr>
                  {#each page.columns as c, i (i)}<th scope="col">
                      {c.name} <span class="s-type">{c.type}</span>
                    </th>{/each}
                </tr>
              </thead>
              <tbody>
                {#each page.rows.slice(0, first) as row, r (r)}
                  <tr>
                    {#each row as v, i (i)}
                      {@const t = cellText(v)}
                      <td class:s-null={t === null}>{t ?? "NULL"}</td>
                    {/each}
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
      {/if}
    {/if}
  {/if}
</div>

<style>
  .s-wrap {
    display: grid;
    gap: var(--space-3);
  }
  .s-text {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .s-cost,
  .s-meta,
  .s-failed {
    margin: 0;
  }
  .s-actions {
    display: flex;
    gap: var(--space-3);
    align-items: center;
  }
  .s-scroll {
    overflow: auto;
    max-height: 32rem;
  }
  .s-type,
  .s-null {
    color: var(--muted);
  }
</style>
