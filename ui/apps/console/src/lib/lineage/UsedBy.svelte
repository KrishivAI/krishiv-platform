<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What uses the object, on its Lineage tab: the definitions that name it, then what was seen to be made from it and is
     not among them. The definitions are read themselves, not from what ran, so it never says when something was last
     used. An empty answer says what was not looked at, never that nothing uses it. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { type Near, oldestOf, pageOf, usedByQuery } from "./lineage.ts";
  import { accessText, kindText, nearText, notRecordedText, shortName } from "./words.ts";

  let {
    ws,
    node,
    dayText,
    targets,
    of,
  }: {
    ws: string;
    node: string;
    dayText: (iso: string) => string;
    /** What was recorded as made from the object. */
    targets: readonly Near[];
    /** The object's own full name: the others are named without its catalog. */
    of: string;
  } = $props();

  const uid = $props.id();
  const uses = createInfiniteQuery(() => ({ ...usedByQuery(ws, node), retry: false }));
  const rows = $derived(uses.data?.pages.flatMap((p) => p.items) ?? []);
  const named = $derived(new Set(rows.map((use) => use.name)));
  const seen = $derived(targets.filter((t) => !t.node.name || !named.has(t.node.name)));
  // Every page says the same about the whole answer; the newest one read is the most current.
  const coverage = $derived(uses.data?.pages.at(-1)?.coverage);
  const oldest = $derived(oldestOf(rows));
  const list = $derived(new Intl.ListFormat(locale()));
  const unread = $derived((coverage?.incomplete_total ?? 0) - (coverage?.incomplete.length ?? 0));
</script>

<section class="u-uses" aria-labelledby="{uid}-uses">
  <h2 id="{uid}-uses">{m.usedBy()}</h2>
  {#if uses.isError && !uses.isFetchNextPageError}
    <ErrorState read error={uses.error} onRetry={() => void uses.refetch()} />
  {:else if !coverage}
    <Loading />
  {:else}
    {#if rows.length + seen.length > 0}
      <ul class="k-list">
        {#each rows as use (`${use.kind}:${use.id}:${use.part ?? ""}:${use.access}`)}
          <ListRow
            name={[shortName({ id: use.id, name: use.name }, of), use.part].filter(Boolean).join(" · ")}
            href={pageOf(ws, { name: use.name })}
            line={m.kindAnd({ kind: kindText(use.kind), what: accessText(use.access) })}
          />
        {/each}
        {#each seen as near (near.node.id)}
          <ListRow name={shortName(near.node, of)} href={pageOf(ws, near.node)} line={nearText(near)} />
        {/each}
      </ul>
      <More list={uses} label={m.more()} />
      {#if rows.length > 0}
        <p class="u-note">{oldest ? m.usedBySince({ date: dayText(oldest) }) : m.usedByFrom()}</p>
      {/if}
    {:else}
      <Empty title={m.usedByNone()} />
    {/if}
    {#if coverage.incomplete.length > 0}
      <p class="u-note">
        {m.usedByIncomplete({ names: list.format(coverage.incomplete.map((d) => d.name)) })}
        {#if unread > 0}{m.usedByIncompleteMore({ count: unread })}{/if}
      </p>
    {/if}
    {#if coverage.not_recorded.length > 0}
      <p class="u-note">{m.usedByNotRecorded({ kinds: list.format(coverage.not_recorded.map(notRecordedText)) })}</p>
    {/if}
    <p class="u-note">{m.usedByHidden()}</p>
  {/if}
</section>

<style>
  .u-uses {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  h2 {
    margin: 0;
    font-size: var(--t-section);
  }
  .u-note {
    margin: 0;
    color: var(--text-2);
    overflow-wrap: anywhere;
  }
</style>
