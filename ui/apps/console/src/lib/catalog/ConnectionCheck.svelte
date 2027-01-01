<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A connection's test and what it found. The server keeps no last result to read, so the page shows the one it
     waited for, and keeps it while the connection is unchanged (a look at another page and back). Leaving the page stops
     only the waiting. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/external.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { codeParts, verdictOf, type Proved } from "./connection-test.ts";
  import { testConnection, type Operation } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";

  let {
    ws,
    id,
    version,
  }: {
    ws: string;
    id: string;
    /** The connection's version: a result of an older one says nothing of this one. */
    version: number;
  } = $props();

  const client = useQueryClient();
  const uid = $props.id();
  const leaving = new AbortController();
  $effect(() => () => leaving.abort());

  type Ended = { op: Operation | undefined };
  const last = createQuery(() => ({
    queryKey: keys.connectionTest(ws, id, version),
    queryFn: (): Ended => ({ op: undefined }),
    enabled: false,
  }));
  const test = createMutation(() => ({
    mutationFn: async ({ key }: { key: readonly unknown[] }) => ({
      key,
      op: await testConnection(ws, id, leaving.signal),
    }),
    onSuccess: ({ key, op }) => client.setQueryData<Ended>(key, { op }),
  }));
  const run = () => test.mutate({ key: keys.connectionTest(ws, id, version) });

  const shown = $derived(test.isPending || test.isError ? undefined : last.data);
  const verdict = $derived(shown && verdictOf(shown.op));
  const error = $derived(shown?.op?.error ?? undefined);
  const PROVED: Record<Proved, () => string> = {
    database: m.provedDatabase,
    login: m.provedLogin,
    reach: m.provedReach,
  };
</script>

{#snippet sentence(text: string)}
  <p>
    {#each codeParts(text) as part, i (i)}{#if part.code}<code>{part.text}</code>{:else}{part.text}{/if}{/each}
  </p>
{/snippet}

{#snippet support(parts: (string | null | undefined)[])}
  {@const said = parts.filter(Boolean)}
  {#if said.length > 0}
    <details>
      <summary>{m.support()}</summary>
      <p><code>{said.join(" · ")}</code></p>
    </details>
  {/if}
{/snippet}

<section class="k-panel" aria-labelledby="{uid}-t">
  <div class="k-panel-head">
    <h2 id="{uid}-t">{m.checkTitle()}</h2>
    <span class="spacer"></span>
    <button class="k-btn k-btn--sm" type="button" disabled={test.isPending} onclick={run}>
      {shown || test.isError ? m.checkAgain() : m.checkRun()}
    </button>
  </div>
  <div class="k-panel-body cc">
    <div role="status" class:sr-only={!test.isPending && verdict?.is !== "works"}>
      {#if test.isPending}
        <p>{m.checkRunning()}</p>
        <p class="muted">{m.checkTakes()}</p>
      {:else if verdict?.is === "works"}
        <div class="k-callout k-callout--ok">
          <Icon name="check" />
          <p>{m.checkWorks()}</p>
        </div>
      {/if}
    </div>
    {#if test.isError}
      <ErrorState error={test.error} title={m.checkUntested()} />
    {:else if verdict?.is === "works"}
      {#each verdict.notes as note, i (i)}
        <div class="k-callout k-callout--plain">
          <Icon name="info" />
          <div>
            <p><strong>{note.name === "cdc_setup" ? m.checkNoChanges() : m.checkNote()}</strong></p>
            {#if note.message}{@render sentence(note.message)}{/if}
            {#if note.fix}{@render sentence(note.fix)}{/if}
          </div>
        </div>
      {/each}
    {:else if verdict?.is === "refused"}
      <div class="k-callout k-callout--err" role="alert">
        <Icon name="err" />
        <div>
          <p><strong>{verdict.check.message}</strong></p>
          {#if verdict.proved}<p>{PROVED[verdict.proved]()}</p>{/if}
          {#if verdict.check.fix}{@render sentence(verdict.check.fix)}{/if}
          {@render support([verdict.check.name, verdict.check.reason, verdict.check.sqlstate, error?.support_id])}
        </div>
      </div>
    {:else if verdict}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <div>
          <p><strong>{m.checkUntested()}</strong></p>
          {#if verdict.noWorker}
            <p>{m.checkNoWorker()}</p>
            <p>{m.checkTell()}</p>
          {:else}
            {@render sentence(error?.message ?? m.checkNoAnswer())}
            {#if error?.hint}{@render sentence(error.hint)}{/if}
          {/if}
          {@render support([error?.class, error?.support_id])}
        </div>
      </div>
    {:else if !test.isPending}
      <p class="muted">{m.checkNever()}</p>
    {/if}
  </div>
</section>

<style>
  /* A grid, not a stack: the status line that is only for a screen reader leaves no gap. */
  .cc {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-4);
  }
  .cc p {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .cc .k-callout > div {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
</style>
