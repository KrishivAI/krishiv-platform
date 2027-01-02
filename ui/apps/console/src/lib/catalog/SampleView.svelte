<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Data tab: the first rows, `SELECT * FROM <name> LIMIT 100` on the person's current compute. On a running
     compute they are read when the tab opens; a stopped one is billed once it starts, so it is started only when asked.
     The rows are the first result page, at most 100, in a plain grid: no virtual scroll and none of the SQL
     editor's messages (the page's size budget). -->
<script lang="ts">
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as t from "#lib/i18n/gen/catalog_sample.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { cellText, isNumeric, numberText } from "#lib/sql/cells.ts";
  import { cancelStatement, resultQuery, runStatement, statementQuery } from "#lib/sql/queries.ts";
  import { isTerminal } from "#lib/sql/statement.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { sampleOnce, sampleText } from "./sample.ts";

  let {
    ws,
    parts,
    runId = $bindable(),
    allowed,
    accessHref,
  }: {
    ws: string;
    parts: string[];
    /** The statement this shows, kept by the page: one run is paid for once, also when the tab is left and opened again. */
    runId?: string;
    /** Whether the person may read the rows; undefined while that is not known. */
    allowed: boolean | undefined;
    /** The tab that gives access. */
    accessHref: string;
  } = $props();

  // The list of who has access is the admins' (`menu`), and with it the way to give it.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const admin = $derived(caps.data?.menu.includes("access") ?? false);

  /** What the statement asks for. */
  const LIMIT = 100;
  const text = $derived(sampleText(parts));
  const client = useQueryClient();
  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  type Usable = NonNullable<typeof usable.data>;
  const pick = (from: Usable | undefined) => pickCompute(from?.items ?? [], storedChoice(ws), wsDefault.data);
  const compute = $derived(pick(usable.data));
  const stopped = $derived(compute !== null && compute.state !== "running");

  let runError = $state<unknown>();
  /** The run that failed was nobody's press: trying it again starts no stopped compute either. */
  let failedUnasked = false;
  let starting = $state(false);
  /** Another read was asked for and the compute had stopped: starting it is the person's to say. */
  let confirm = $state(false);
  const run = createQuery(() => statementQuery(ws, runId));
  const s = $derived(run.data);
  const done = $derived(s?.state === "succeeded");
  const result = createInfiniteQuery(() => resultQuery(ws, runId ?? "", done));

  /**
   * `unasked`: nobody pressed a button, so a compute that stopped since the list was read is not started. False when it
   * did stop: the list is new then, and the question shows.
   * One that stops between that read and the statement is still started: a statement cannot ask not to.
   */
  async function sample(unasked = false): Promise<boolean> {
    if (!compute || starting) return true;
    const [w, sql, known] = [ws, text, compute];
    starting = true;
    runError = undefined;
    confirm = false;
    try {
      const id = await sampleOnce(w, sql, async () => {
        const on = unasked ? pick(await client.fetchQuery({ ...usableComputesQuery(w), staleTime: 0 })) : known;
        if (!on || (unasked && on.state !== "running")) return undefined;
        return (await runStatement(w, sql, on.name)).id;
      });
      if (id !== undefined) runId = id;
      else confirm = true;
      return id !== undefined;
    } catch (e) {
      runError = e;
      failedUnasked = unasked;
      return true;
    } finally {
      starting = false;
    }
  }

  /** The run whose cancel failed: it goes on, and costs. */
  let notCancelled = $state<string>();
  async function cancel(): Promise<void> {
    const id = runId;
    notCancelled = undefined;
    if (id)
      await cancelStatement(ws, id).catch(() => {
        notCancelled = id;
      });
    await run.refetch();
  }

  // Once for each opening: a run that failed is tried again only when asked.
  let asked = false;
  $effect(() => {
    if (asked || runId !== undefined || allowed !== true || !compute || stopped) return;
    asked = true;
    void untrack(() => sample(true)).then((sent) => (asked = sent));
  });
  const retry = () => (failedUnasked ? void sample(true).then((sent) => (asked = sent)) : void sample());
  /** Reads the rows again; a compute that stopped meanwhile is asked about first. */
  const again = () => void sample(true);
  /** The run or its rows are no longer kept: asking for them again cannot help, only another run can. */
  const lost = $derived(
    [run.error, result.error].some(
      (e) =>
        e instanceof ApiError &&
        (e.status === 404 || e.status === 410 || e.errorClass === "KRISHIV_STATEMENT_PAGE_GONE"),
    ),
  );

  const asks = $derived(confirm && stopped);

  const busy = $derived(starting || (runId !== undefined && !isTerminal(s?.state) && !run.isError));
  const page = $derived(result.data?.pages[0]);
  const credits = $derived(s?.credits == null ? null : Number(s.credits.toPrecision(s.credits < 1 ? 2 : 3)));
</script>

{#snippet startIt(compute: string)}
  <p class="s-note">{t.sampleStopped({ compute })}</p>
  <div>
    <button class="k-btn" type="button" onclick={() => sample()}>{t.sampleStartRun({ compute })}</button>
  </div>
{/snippet}

{#snippet readAgain()}
  <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={again}>{t.sampleAgain()}</button>
{/snippet}

<div class="s-wrap">
  {#if allowed === false}
    {#snippet giveAccess()}
      <!-- eslint-disable svelte/no-navigation-without-resolve -- the same page, on another tab, already resolved -->
      <a class="k-btn" href={accessHref}>{t.sampleHiddenGive()}</a>
      <!-- eslint-enable svelte/no-navigation-without-resolve -->
    {/snippet}
    <Empty
      title={t.sampleHidden()}
      body={admin ? t.sampleHiddenAdmin() : t.sampleHiddenBody()}
      actions={admin ? giveAccess : undefined}
    />
  {:else if usable.isPending || wsDefault.isPending || allowed === undefined}
    <Loading />
  {:else if usable.isError}
    <ErrorState read error={usable.error} onRetry={() => usable.refetch()} />
  {:else if compute === null}
    <Empty title={t.sampleNoCompute()} body={t.sampleNoComputeBody()} icon="db" />
  {:else if busy}
    <div class="s-line">
      <span role="status">{stopped ? t.sampleStarting({ compute: compute.name }) : t.sampleRunning()}</span>
      <button class="k-btn k-btn--sm" type="button" onclick={cancel} disabled={starting || !runId}>
        {t.sampleCancel()}
      </button>
    </div>
    {#if !starting && notCancelled !== undefined && notCancelled === runId}
      <p class="s-note" role="alert">{t.sampleNotCancelled()}</p>
    {/if}
  {:else if stopped && ((confirm && lost) || (runId === undefined && !runError))}
    {@render startIt(compute.name)}
  {:else if runError}
    <ErrorState error={runError} onRetry={retry} />
  {:else if run.isError}
    <ErrorState read={!lost} error={run.error} onRetry={lost ? again : () => run.refetch()} />
  {:else if s?.state === "failed"}
    <p class="s-note" role="alert">{s.error?.message ?? t.sampleFailed()}</p>
    {#if asks}{@render startIt(compute.name)}{:else}<div>{@render readAgain()}</div>{/if}
  {:else if s?.state === "cancelled"}
    <div class="s-line">
      <span role="status">{t.sampleCancelled()}</span>{#if !asks}{@render readAgain()}{/if}
    </div>
    {#if asks}{@render startIt(compute.name)}{/if}
  {:else if done}
    {#if result.isPending}
      <Loading />
    {:else if result.isError}
      <ErrorState read={!lost} error={result.error} onRetry={lost ? again : () => result.refetch()} />
    {:else if page}
      <div class="s-line">
        <span>
          {[
            page.rows.length >= LIMIT
              ? t.sampleFirst({ count: LIMIT })
              : page.rows.length > 0
                ? t.sampleRows({ count: page.rows.length })
                : null,
            credits === null ? null : t.sampleCost({ count: credits }),
          ]
            .filter(Boolean)
            .join(" · ")}
        </span>
        {#if !asks}{@render readAgain()}{/if}
      </div>
      {#if asks}{@render startIt(compute.name)}{/if}
      {#if page.rows.length === 0}
        <Empty title={t.sampleEmpty()} body="" icon="db" />
      {:else}
        <div class="k-grid-wrap k-grid-wrap--bare s-scroll">
          <table class="k-grid" aria-label={m.tabSample()}>
            <thead>
              <tr>
                {#each page.columns as c, i (i)}<th scope="col" class={{ num: isNumeric(c.type) }}>{c.name}</th>{/each}
              </tr>
            </thead>
            <tbody>
              {#each page.rows as row, r (r)}
                <tr>
                  {#each row as v, i (i)}
                    {@const t = cellText(v)}
                    {@const c = page.columns[i]}
                    {@const num = c !== undefined && isNumeric(c.type)}
                    <td class={{ num }}>
                      {#if t === null}<span class="nul">NULL</span>{:else}{num ? numberText(t, c.name) : t}{/if}
                    </td>
                  {/each}
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .s-wrap {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-3);
  }
  .s-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-3);
    color: var(--muted);
  }
  .s-note {
    margin: 0;
  }
  .s-scroll {
    overflow: auto;
    max-height: 70vh;
  }
  /* The first and the last column stand on the page's edges, as in a result on the SQL page. */
  .s-scroll tr > :first-child {
    padding-left: 0;
  }
  .s-scroll tr > :last-child {
    padding-right: 0;
  }
</style>
