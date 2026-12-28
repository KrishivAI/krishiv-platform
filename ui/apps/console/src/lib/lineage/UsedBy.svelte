<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Which definitions use the object, on its Lineage tab. Read from the definitions themselves, not from what ran, so it
     never says when something was last used. An empty answer says what was not looked at, never that nothing uses it. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import { oldestOf, pageOf, usedByQuery } from "./lineage.ts";
  import { accessText, kindText, notRecordedText } from "./words.ts";

  let { ws, node, dayText }: { ws: string; node: string; dayText: (iso: string) => string } = $props();

  const uid = $props.id();
  const uses = createInfiniteQuery(() => ({ ...usedByQuery(ws, node), retry: false }));
  const rows = $derived(uses.data?.pages.flatMap((p) => p.items) ?? []);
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
    {#if rows.length > 0}
      <p class="u-note">{oldest ? m.usedBySince({ date: dayText(oldest) }) : m.usedByFrom()}</p>
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--cards">
          <thead>
            <tr><th>{m.name()}</th><th>{m.kind()}</th><th>{m.access()}</th></tr>
          </thead>
          <tbody>
            {#each rows as use (`${use.kind}:${use.id}:${use.part ?? ""}:${use.access}`)}
              {@const href = pageOf(ws, { name: use.name })}
              <tr>
                <td class="lead long">
                  <span>
                    {#if href}
                      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- pageOf resolves it -->
                      <a {href}>{use.name}</a>
                    {:else}{use.name}{/if}
                    {#if use.part}<span class="u-part">{use.part}</span>{/if}
                  </span>
                </td>
                <td data-label={m.kind()}>{kindText(use.kind)}</td>
                <td data-label={m.access()}>{accessText(use.access)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <More list={uses} label={m.more()} />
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
  .u-part {
    color: var(--muted);
  }
  .long {
    overflow-wrap: anywhere;
  }
  @media (min-width: 768px) {
    .long {
      white-space: normal;
    }
  }
</style>
