<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table's History tab: its commits, newest first, each with what it did to the rows and Restore as a statement to
     copy, then how the table grew. Its own chunk. -->
<script lang="ts">
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { membersQuery } from "#lib/access/members.ts";
  import { publicId } from "#lib/api/public-id.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as t from "#lib/i18n/gen/tablestats.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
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
  // The numbers are of `main` only, the commits also of branches and staged work: the newest of these is the table now.
  const now = $derived(statItems[0]?.id);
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

  // A commit has the id of who made it; the name is known for whoever is here now.
  const members = createQuery(() => ({ ...membersQuery(ws), retry: false }));
  const names = $derived(new Map((members.data ?? []).map((x) => [x.id, x.name])));
  /** The commit names a person or service principal by the stored id, and the platform's own work by its kind. */
  const who = ({ committed_by: id }: CommitItem) =>
    id ? (names.get(publicId("usr", id)) ?? names.get(publicId("sp", id)) ?? id) : t.historyPlatform();

  const OPERATIONS: Record<string, () => string> = {
    append: m.opAppend,
    overwrite: m.opOverwrite,
    delete: m.opDelete,
    replace: m.opReplace,
  };
  /**
   * What a commit did to the rows, in words; empty when its summary does not say. The counts are those of the files
   * it added and removed: a delete that rewrites files writes the surviving rows again, so only an append "added" them.
   */
  function changes(s: StatsItem | undefined): string[] {
    if (!s) return [];
    if (s.moved != null) return [s.moved === "forward" ? t.forward() : t.rollback()];
    const added = s.operation === "append" && !s.deleted_records ? t.appended : t.added;
    return [
      ...(s.added_records ? [added({ count: s.added_records })] : []),
      ...(s.deleted_records ? [t.deleted({ count: s.deleted_records })] : []),
      ...(s.inconsistent ? [t.inconsistent()] : []),
    ];
  }
  const nameOf = (c: CommitItem) =>
    changes(statOf.get(c.id)).join(", ") || (OPERATIONS[c.operation ?? ""]?.() ?? m.opOther());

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
{:else if commits.isError && !commits.isFetchNextPageError}
  <ErrorState read error={commits.error} onRetry={() => commits.refetch()} />
{:else if commitItems.length === 0 && !commits.hasNextPage}
  <Empty title={m.historyNone()} body="" icon="db" />
{:else}
  <ul class="k-list h-commits" aria-label={m.tabHistory()}>
    {#each commitItems as c (c.id)}
      {#snippet restore()}
        <button class="k-btn k-btn--sm" type="button" onclick={() => askRestore(c)}>{m.restore()}</button>
      {/snippet}
      <ListRow
        name={nameOf(c)}
        line={m.historyBy({
          when: dateText(c.committed_at),
          who: members.isLoading ? "…" : who(c),
        })}
        end={c.id === now ? m.historyNow() : c.restore_statement ? restore : undefined}
      />
    {/each}
  </ul>
  <More list={older} label={m.historyMore()} />
{/if}

<section class="o-stats" aria-label={t.title()}>
  {#if stats.isPending}
    <Loading />
  {:else if stats.isError && !stats.isFetchNextPageError}
    <ErrorState read error={stats.error} onRetry={() => stats.refetch()} />
  {:else if statItems.length === 0}
    <Empty title={t.none()} body={t.noneBody()} icon="db" />
  {:else}
    <StatsView items={statItems} />
    <!-- The commits' button reads both lists; this one is for a failed page, and for numbers older than the commits. -->
    {#if stats.isFetchNextPageError || (stats.hasNextPage && !commits.isPending && !commits.hasNextPage)}
      <More list={stats} label={t.older()} />
    {/if}
  {/if}
</section>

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
  /* When and by whom is never cut. */
  .h-commits :global(.line) {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .o-stats {
    margin-top: var(--space-8);
  }
  .o-statement {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
