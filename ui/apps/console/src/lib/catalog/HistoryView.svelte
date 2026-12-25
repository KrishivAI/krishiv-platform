<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table's History tab: how fresh and how large the table is, then its commits, newest first, with the rows each
     one wrote and removed, and Restore as a statement to copy. Its own chunk. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as t from "#lib/i18n/gen/tablestats.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import { commitsQuery, type CommitItem } from "./objects.ts";
  import StatsView from "./StatsView.svelte";
  import { statsQuery, type StatsItem } from "./tablestats.ts";

  let { ws, id, name, dateText }: { ws: string; id: string; name: string; dateText: (iso: string) => string } =
    $props();

  const commits = createInfiniteQuery(() => commitsQuery(ws, id));
  const commitItems = $derived(commits.data?.pages.flatMap((p) => p.items) ?? []);
  // The numbers of the same commits: read apart, so a person who may not read them still sees the commits.
  const stats = createInfiniteQuery(() => statsQuery(ws, id));
  const statItems = $derived(stats.data?.pages.flatMap((p) => p.items) ?? []);
  const statOf = $derived(new Map(statItems.map((s) => [s.id, s])));
  const older = {
    get error() {
      return commits.error;
    },
    get hasNextPage() {
      return commits.hasNextPage;
    },
    get isFetchingNextPage() {
      return commits.isFetchingNextPage;
    },
    get isFetchNextPageError() {
      return commits.isFetchNextPageError;
    },
    fetchNextPage() {
      if (stats.hasNextPage && !stats.isFetchingNextPage) void stats.fetchNextPage();
      return commits.fetchNextPage();
    },
  };

  /**
   * What a commit did to the rows, in words; empty when its summary does not say. The counts are those of the files
   * it added and removed: a delete that rewrites files writes the surviving rows again, so never "added".
   */
  function changes(s: StatsItem | undefined): string[] {
    if (!s) return [];
    if (s.moved != null) return [s.moved === "forward" ? t.forward() : t.rollback()];
    return [
      ...(s.added_records ? [t.added({ count: s.added_records })] : []),
      ...(s.deleted_records ? [t.deleted({ count: s.deleted_records })] : []),
      ...(s.inconsistent ? [t.inconsistent()] : []),
    ];
  }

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

<section class="o-stats" aria-label={t.title()}>
  {#if stats.isPending}
    <Loading />
  {:else if stats.isError && !stats.isFetchNextPageError}
    <ErrorState read error={stats.error} onRetry={() => stats.refetch()} />
  {:else if statItems.length === 0}
    <Empty title={t.none()} body={t.noneBody()} icon="db" />
  {:else}
    <StatsView items={statItems} more={stats.hasNextPage} {dateText} />
    <!-- The commits' button reads both lists; this one is for a failed page, and for numbers older than the commits. -->
    {#if stats.isFetchNextPageError || (stats.hasNextPage && !commits.isPending && !commits.hasNextPage)}
      <More list={stats} label={t.older()} />
    {/if}
  {/if}
</section>

{#if copied}<p role="status">{m.restoreCopied()}</p>{/if}
{#if commits.isPending}
  <Loading />
{:else if commits.isError && !commits.isFetchNextPageError}
  <ErrorState read error={commits.error} onRetry={() => commits.refetch()} />
{:else if commitItems.length === 0 && !commits.hasNextPage}
  <Empty title={m.historyNone()} body="" icon="db" />
{:else}
  <div class="k-grid-wrap">
    <table class="k-grid k-grid--rows o-history" aria-label={m.tabHistory()}>
      <thead>
        <tr>
          <th scope="col">{m.colWhen()}</th>
          <th scope="col">{m.colChange()}</th>
          <th scope="col">{m.colRows()}</th>
          <th scope="col">{m.colSnapshot()}</th>
          <th scope="col" class="acts"><span class="sr-only">{m.colActions()}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each commitItems as c (c.id)}
          <tr>
            <td class="lead">{dateText(c.committed_at)}</td>
            <td>{m.historyLine({ operation: c.operation ?? "commit", who: c.committed_by })}</td>
            <td>
              {#each changes(statOf.get(c.id)) as change (change)}<span class="o-change">{change}</span>{/each}
            </td>
            <td data-label={m.colSnapshot()}>
              {#if c.snapshot_id == null}{m.historyNoSnapshot()}{:else}<code>{c.snapshot_id}</code>{/if}
            </td>
            <td class="acts o-restore">
              {#if c.restore_statement}
                <button class="k-btn k-btn--sm" type="button" onclick={() => askRestore(c)}>{m.restore()}</button>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  <More list={older} label={m.historyMore()} />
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
  .o-stats {
    margin-bottom: var(--space-6);
  }
  .o-change {
    display: block;
  }
  /* Beside the tree there is no room for five columns on one line each: the cells wrap, the button stays on screen. */
  .o-history td {
    white-space: normal;
  }
  .o-history code {
    overflow-wrap: anywhere;
  }
  @media (min-width: 768px) {
    .o-history td {
      padding-block: 6px;
    }
  }
  /* A named button is wider than the "…" the row keeps room for: it takes its own place after the facts. */
  @media (max-width: 767px) {
    .o-history tbody tr {
      padding-right: 14px;
    }
    .o-history tbody td.o-restore {
      position: static;
      order: 4;
      margin-left: auto;
    }
  }
  .o-statement {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
