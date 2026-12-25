<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An audit trail (a workspace's, or the organization's): the search form, the records newest first, and one record.
     It reads when a person opens it, searches, reads again or asks for more, and at no other time. -->
<script lang="ts">
  import "./audit.css";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/audit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Filters from "./Filters.svelte";
  import Record from "./Record.svelte";
  import {
    filtersOf,
    outcomeText,
    outcomeTone,
    partyName,
    problemOf,
    searchOf,
    suggestions,
    timeText,
    whoText,
    type AuditEntry,
    type AuditFilters,
  } from "./model.ts";
  import { actionsQuery, trailQuery, type ReadPage } from "./queries.ts";

  let {
    scope,
    read,
    search,
    principal,
    people = [],
    me,
    onnavigate,
  }: {
    /** The workspace, or "/org": what the cached pages belong to. */
    scope: string;
    read: ReadPage;
    /** The address's query: the search. */
    search: string;
    /** On one person's page: whose records these are, whatever the address says; the form does not ask for a person. */
    principal?: string;
    people?: { id: string; name: string }[];
    me?: { id: string; name: string } | undefined;
    /** Goes to this page with another query string. */
    onnavigate: (search: string) => void;
  } = $props();

  const filters = $derived.by(() => {
    const asked = filtersOf(new URLSearchParams(search));
    return principal === undefined ? asked : { ...asked, principal };
  });
  let reads = $state(0);
  /** When the search ends, so its pages never shift. It moves in one step with the address, or with Read again: moved
      before the address, it would read the old search once more. */
  const asOf = $derived.by(() => {
    void search;
    void reads;
    return Date.now();
  });
  const problem = $derived(problemOf(filters, asOf));

  const trail = createInfiniteQuery(() => ({
    ...trailQuery(scope, read, filters, asOf, reads),
    enabled: !problem,
  }));
  const actions = createQuery(() => actionsQuery());
  const names = $derived(suggestions(actions.data ?? []));
  const rows = $derived(trail.data?.pages.flatMap((p) => p.items) ?? []);

  let opened = $state<AuditEntry | undefined>();

  function go(next: AuditFilters) {
    const to = searchOf(next);
    if (to === searchOf(filters)) reads += 1;
    else onnavigate(to);
  }

  const refused = $derived(trail.error instanceof ApiError ? trail.error.status : 0);
</script>

<Filters {filters} fixed={principal !== undefined} {people} {me} actions={names} onsearch={go} />

{#if problem}
  <p class="k-callout" role="status">{problem}</p>
{:else if trail.isPending}
  <Loading lines={6} />
{:else if trail.isError && rows.length === 0}
  {#if refused === 403 && filters.principal}
    <Empty title={m.notYours()} body={m.notYoursBody()} icon="audit" />
  {:else}
    <ErrorState
      read
      error={trail.error}
      title={refused === 400 ? m.badSearch() : undefined}
      onRetry={() => (reads += 1)}
    />
  {/if}
{:else if rows.length === 0}
  <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="audit">
    {#snippet actions()}
      <button type="button" class="k-btn" onclick={() => (reads += 1)}>{m.refresh()}</button>
    {/snippet}
  </Empty>
{:else}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.tableLabel()}>
    <table class="k-grid k-grid--cards au-grid">
      <thead>
        <tr>
          <th scope="col">{m.colAction()}</th>
          <th scope="col">{m.colTime()}</th>
          <th scope="col">{m.colPerson()}</th>
          <th scope="col">{m.colObject()}</th>
          <th scope="col">{m.colOutcome()}</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as e (e.id)}
          {@const at = timeText(e.at, locale())}
          <tr>
            <td class="lead" data-label={m.colAction()}>
              <button
                type="button"
                class="au-open"
                aria-label={m.openRecord({ action: e.action, time: at })}
                onclick={() => (opened = e)}
              >
                {#each e.action.split(/(?<=\.)/) as part, i (i)}{#if i > 0}<wbr />{/if}{part}{/each}
              </button>
            </td>
            <td data-label={m.colTime()}><time datetime={e.at}>{at}</time></td>
            <td data-label={m.colPerson()}>
              <span class="au-wrap">
                {whoText(e)}
                {#if e.actor}<span class="au-quiet">{m.through({ name: partyName(e.actor) })}</span>{/if}
              </span>
            </td>
            <td data-label={m.colObject()}>
              {#if e.object}
                <span class="au-wrap">
                  <span class="au-quiet">{e.object.kind}</span>
                  {e.object.name || e.object.id || ""}
                </span>
              {/if}
            </td>
            <td data-label={m.colOutcome()}>
              <span class="au-wrap">
                <span class="k-badge {outcomeTone(e.outcome)}">{outcomeText(e.outcome)}</span>
                {#if (e.repeat_count ?? 1) > 1}
                  <span class="au-quiet au-times">{m.times({ count: e.repeat_count ?? 1 })}</span>
                {/if}
              </span>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  <div class="k-grid-foot">
    <span role="status">{m.shown({ count: rows.length })}</span>
    {#if trail.hasNextPage}
      <button
        type="button"
        class="k-btn k-btn--sm"
        disabled={trail.isFetchingNextPage}
        onclick={() => void trail.fetchNextPage()}
      >
        {trail.isFetchingNextPage ? m.readingMore() : m.showMore()}
      </button>
    {/if}
    <span class="au-asof">
      <span class="au-quiet">{m.asOf({ time: timeText(new Date(asOf).toISOString(), locale(), true) })}</span>
      <button type="button" class="k-btn k-btn--sm" onclick={() => (reads += 1)}>{m.refresh()}</button>
    </span>
  </div>
  {#if trail.isFetchNextPageError}<ErrorState read error={trail.error} />{/if}
{/if}

<Record bind:entry={opened} onsearch={go} />
