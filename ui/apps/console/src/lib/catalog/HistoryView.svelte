<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table's History tab: its commits, newest first, and Restore as a statement to copy. Its own chunk. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { commitsQuery, type CommitItem } from "./objects.ts";

  let { ws, id, name, dateText }: { ws: string; id: string; name: string; dateText: (iso: string) => string } =
    $props();

  const commits = createInfiniteQuery(() => commitsQuery(ws, id));
  const commitItems = $derived(commits.data?.pages.flatMap((p) => p.items) ?? []);

  let restoreOpen = $state(false);
  let restoring = $state<CommitItem | undefined>();
  let copied = $state(false);
  function askRestore(c: CommitItem) {
    restoring = c;
    copied = false;
    restoreOpen = true;
  }
  async function copyRestore() {
    if (!restoring?.restore_statement) return;
    try {
      await navigator.clipboard.writeText(restoring.restore_statement);
      restoreOpen = false;
      copied = true;
    } catch {
      // No clipboard (permission or an insecure page): the dialog stays open with the statement to select.
    }
  }
</script>

{#if copied}<p role="status">{m.restoreCopied()}</p>{/if}
{#if commits.isPending}
  <Loading />
{:else if commits.isError}
  <ErrorState read error={commits.error} onRetry={() => commits.refetch()} />
{:else if commitItems.length === 0}
  <Empty title={m.historyNone()} body="" icon="db" />
{:else}
  <ol class="o-history" aria-label={m.tabHistory()}>
    {#each commitItems as c (c.id)}
      <li>
        <span>{dateText(c.committed_at)}</span>
        <span>{m.historyLine({ operation: c.operation ?? "commit", who: c.committed_by })}</span>
        <span>
          {c.snapshot_id == null ? m.historyNoSnapshot() : m.historySnapshot({ id: c.snapshot_id })}
        </span>
        {#if c.restore_statement}
          <button class="k-btn k-btn--sm" type="button" onclick={() => askRestore(c)}>{m.restore()}</button>
        {/if}
      </li>
    {/each}
  </ol>
  {#if commits.hasNextPage}
    <button class="k-btn k-btn--ghost" type="button" onclick={() => commits.fetchNextPage()}>
      {m.historyMore()}
    </button>
  {/if}
{/if}

<Confirm
  bind:open={restoreOpen}
  title={m.restoreTitle({ name: name, id: restoring?.snapshot_id ?? "" })}
  action={m.restoreCopy()}
  onconfirm={copyRestore}
>
  <p>{m.restoreBody()}</p>
  <pre class="o-statement"><code>{restoring?.restore_statement ?? ""}</code></pre>
</Confirm>

<style>
  .o-history {
    display: grid;
    gap: var(--space-2);
    padding: 0;
    list-style: none;
  }
  .o-history li {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    align-items: center;
  }
  .o-statement {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
