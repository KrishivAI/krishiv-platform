<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An audit trail (a workspace's, the organization's, or the installation's): the search form, the records newest first, and one record.
     It reads when a person opens it, searches, reads again or asks for more, and at no other time. -->
<script lang="ts">
  import "./audit.css";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { namesWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/audit.ts";
  import * as t from "#lib/i18n/gen/table.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";
  import Filters from "./Filters.svelte";
  import {
    addressOf,
    filtersOf,
    NO_FILTERS,
    outcomeText,
    outcomeTone,
    objectName,
    partyName,
    problemOf,
    searchOf,
    suggestions,
    timeText,
    whoText,
    type AuditEntry,
    type AuditFilters,
  } from "./model.ts";
  import { actionsQuery, recordQuery, trailQuery, type ReadPage, type ReadRecord } from "./queries.ts";

  let {
    scope,
    read,
    readOne,
    path,
    keep = {},
    principal,
    people,
    teams = [],
    me,
    personHref,
  }: {
    /** The workspace, "/org" or "/install": what the cached pages belong to. */
    scope: string;
    read: ReadPage;
    /** Reads a record that is in the address and not in the rows. */
    readOne: ReadRecord;
    /** This page's resolved address, without its query: the query holds the search and the open record. */
    path: string;
    /** Parameters of the page's own that its address keeps, such as the open tab. */
    keep?: Record<string, string>;
    /** On one person's page: whose records these are, whatever the address says; the form does not ask for a person. */
    principal?: string;
    /** Absent: the records name no person, so the search offers none. */
    people?: { id: string; name: string }[] | undefined;
    /** Named where a record is about one; the Person field does not offer them. */
    teams?: { id: string; name: string }[];
    me?: { id: string; name: string } | undefined;
    /** The page of a person, if there is one the reader may open; without it names are plain text. */
    personHref?: ((id: string) => string | undefined) | undefined;
  } = $props();

  const known = $derived(new Map([...(people ?? []), ...teams, ...(me ? [me] : [])].map((p) => [p.id, p.name])));
  // A second link of a finger's height would make a phone's rows half as tall again; the opened record has it.
  const phone = new MediaQuery("(max-width: 767px)");
  const params = $derived(shownUrl().searchParams);
  const filters = $derived.by(() => {
    const typed = filtersOf(params);
    return principal === undefined ? typed : { ...typed, principal };
  });
  /** What the address says of a search: a person the page gives is not part of it. */
  const asked = (f: AuditFilters) => searchOf(principal === undefined ? f : { ...f, principal: "" });
  /** The address's search without the open record: opening or closing a record must read nothing. */
  const own = $derived(asked(filters));
  let reads = $state(0);
  /** When the search ends, so its pages never shift. It moves in one step with the address, or with Read again: moved
      before the address, it would read the old search once more. */
  const asOf = $derived.by(() => {
    void own;
    void reads;
    return Date.now();
  });
  const problem = $derived(problemOf(filters, asOf));

  const trail = createInfiniteQuery(() => ({
    ...trailQuery(scope, read, filters, asOf, reads),
    enabled: !problem,
    placeholderData: keepPreviousData,
  }));
  const actions = createQuery(() => actionsQuery());
  const names = $derived(suggestions(actions.data ?? []));
  const rows = $derived(trail.data?.pages.flatMap((p) => p.items));
  const refused = $derived(trail.error instanceof ApiError ? trail.error.status : 0);

  const wanted = $derived(params.get("record") ?? "");
  const listed = $derived(rows?.find((e) => e.id === wanted));
  const settled = $derived(Boolean(problem) || (!trail.isPending && !trail.isPlaceholderData));
  const one = createQuery(() => ({
    ...recordQuery(scope, readOne, wanted),
    enabled: wanted !== "" && settled && !listed,
  }));
  const opened = $derived(wanted ? (listed ?? one.data) : undefined);

  // The record's dialog loads when one is first opened, and stays: it closes itself when the address drops the record.
  const recordDetail = () => import("./Record.svelte");
  let openedOne = $state(false);
  $effect(() => {
    if (opened) openedOne = true;
  });

  const readAgain = () => (reads += 1);
  const recordHref = (id: string) => addressOf(path, own, keep, id);

  function go(next: AuditFilters) {
    const to = asked(next);
    if (to === own) {
      if (wanted) closeRecord();
      readAgain();
      return;
    }
    // A search from a record takes the record's place, so Back returns to the list it was opened from.
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    void goto(addressOf(path, to, keep), { reset: false, replace: page.state.recordOpened ?? false });
  }

  function openRecord(event: MouseEvent, id: string) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    void goto(recordHref(id), { shallow: true, reset: false, state: { recordOpened: true } });
  }

  function closeRecord() {
    if (page.state.recordOpened) history.back();
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it
    else void goto(addressOf(path, own, keep), { replace: true, shallow: true, reset: false });
  }

  const columns = $derived<TableColumn<AuditEntry>[]>([
    { id: "action", name: m.colAction(), kind: "lead", show: "always", cell: actionCell },
    { id: "time", name: m.colTime(), cell: timeCell },
    { id: "who", name: m.colPerson(), cell: whoCell },
    { id: "object", name: m.colObject(), cell: objectCell },
    { id: "outcome", name: m.colOutcome(), kind: "state", cell: outcomeCell },
  ]);
</script>

{#snippet actionCell(e: AuditEntry)}
  <!-- eslint-disable svelte/no-navigation-without-resolve -- the page resolved it -->
  <a
    class="k-row-link"
    href={recordHref(e.id)}
    aria-label={m.openRecord({ action: e.action, time: timeText(e.at, locale()) })}
    onclick={(event) => openRecord(event, e.id)}
  >
    {#each e.action.split(/(?<=\.)/) as part, i (i)}{#if i > 0}<wbr />{/if}{part}{/each}
  </a>
  <!-- eslint-enable svelte/no-navigation-without-resolve -->
{/snippet}

{#snippet timeCell(e: AuditEntry)}
  <time datetime={e.at}>{timeText(e.at, locale())}</time>
{/snippet}

{#snippet whoCell(e: AuditEntry)}
  {@const href = !phone.current && e.principal && personHref?.(e.principal.id)}
  <span class="au-wrap">
    {#if href}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
      <a {href}>{whoText(e)}</a>
    {:else}
      {whoText(e)}
    {/if}
    {#if e.actor}<span class="au-quiet">{m.through({ name: partyName(e.actor) })}</span>{/if}
  </span>
{/snippet}

{#snippet objectCell(e: AuditEntry)}
  {#if e.object}
    <span class="au-wrap">
      <span class="au-quiet">{e.object.kind}</span>
      <!-- The one workspace is not named; the opened record still holds what was written. -->
      {e.object.kind === "workspace" && !namesWorkspace(e.object) ? "" : objectName(e, known) || e.object.id || ""}
    </span>
  {:else}
    <span class="nul">{t.noValue()}</span>
  {/if}
{/snippet}

{#snippet outcomeCell(e: AuditEntry)}
  <span class="au-wrap">
    <span class="k-badge {outcomeTone(e.outcome)}">{outcomeText(e.outcome)}</span>
    {#if (e.repeat_count ?? 1) > 1}
      <span class="au-quiet au-times">{m.times({ count: e.repeat_count ?? 1 })}</span>
    {/if}
  </span>
{/snippet}

{#snippet again()}
  <button type="button" class="k-btn k-btn--sm" onclick={readAgain}>{m.refresh()}</button>
{/snippet}

{#snippet empty()}
  <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="audit" actions={again} />
{/snippet}

<Filters {filters} fixed={principal !== undefined} {people} {me} actions={names} onsearch={go} />

{#if wanted && !listed && one.isError}
  {#if one.error instanceof ApiError && one.error.status === 404}
    <p class="k-callout" role="status">{m.recordMissing()}</p>
  {:else}
    <ErrorState read error={one.error} onRetry={() => void one.refetch()} />
  {/if}
{/if}

{#if problem}
  <p class="k-callout" role="status">{problem}</p>
{:else if !rows && refused === 403 && filters.principal}
  <Empty title={m.notYours()} body={m.notYoursBody()} icon="audit" />
{:else if !rows && refused === 400}
  <ErrorState read error={trail.error} title={m.badSearch()} onRetry={readAgain} />
{:else}
  <div class="au-list">
    <LazyTable
      label={m.tableLabel()}
      list={{
        rows,
        complete: false,
        loading: trail.isFetching,
        error: trail.error,
        retry: rows ? () => void trail.fetchNextPage() : readAgain,
        more:
          rows?.length && trail.hasNextPage && !trail.isPlaceholderData ? () => void trail.fetchNextPage() : undefined,
      }}
      key={(e) => e.id}
      {columns}
      {empty}
      clearFilters={own ? () => go(NO_FILTERS) : undefined}
    />
  </div>
  {#if rows && (rows.length > 0 || own)}
    <div class="au-asof">
      {#if !trail.isPlaceholderData}
        <span class="au-quiet">{m.asOf({ time: timeText(new Date(asOf).toISOString(), locale(), true) })}</span>
      {/if}
      {@render again()}
    </div>
  {/if}
{/if}

{#if openedOne}
  <Lazy load={recordDetail}>
    {#snippet children(RecordDetail)}
      <RecordDetail entry={opened} names={known} onclose={closeRecord} onsearch={go} {personHref} />
    {/snippet}
  </Lazy>
{/if}
