<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Recently deleted, `/w/{ws}/catalog/__deleted` (the catch-all catalog route shows it: a route of its own adds to
     every page's first JavaScript):
     what was dropped and can still come back, newest first, a schema's or catalog's tree under it, days left before
     the purge, Undrop (grants come back with it) and Delete now (PURGE). Filters live in the address: `?kind=`,
     `?within=<dropped catalog or schema id>` (what went with its drop) and `?parent=<catalog or schema id>` (what
     was directly in it: a live folder's "Recently deleted here"). A row whose schema or catalog is still in the trash
     says so and offers no Undrop until that comes back. A reused name asks for a new one
     (UNDROP ... AS). The list holds only rows the caller owns or dropped (all for a workspace admin); a 403 means it may not
     create that kind in the parent. Delete now is refused (403) to a non-admin for anything with files.
     The routes follow the catalog API's draft shapes until platformd serves them. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- filterHref: this page resolved, plus its own query string (droppedSearch) */
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import {
    DROPPED_KINDS,
    daysLeft,
    droppedFilters,
    droppedQuery,
    droppedSearch,
    groupDropped,
    nameParts,
    purge,
    purgeRefusal,
    undrop,
    undropRefusal,
    withinName,
    type DroppedFilters,
    type DroppedKind,
    type DroppedObject,
    type PurgeAnswer,
    type UndropAnswer,
  } from "#lib/catalog/objects.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  let { ws }: { ws: string } = $props();
  const client = useQueryClient();
  const filters = $derived(droppedFilters(page.url.searchParams));
  const filtered = $derived(filters.kind !== undefined || filters.within !== undefined || filters.parent !== undefined);
  const list = createInfiniteQuery(() =>
    droppedQuery(ws, { kind: filters.kind, within: filters.within, parent: filters.parent }),
  );
  const items = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const inside = $derived(withinName(filters.name, items));
  const groups = $derived(groupDropped(items));
  const retention = $derived(list.data?.pages[0]?.retention_days ?? 7);
  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );

  let refused = $state<Record<string, string>>({});
  let busy = $state<string | undefined>();
  /** The last thing done, for the status line above the list. */
  let done = $state<{ text: string; path?: string; note?: string } | undefined>();
  /** The row whose name was reused, for the new-name dialog. */
  let renaming = $state<DroppedObject | undefined>();
  let renameOpen = $state(false);
  let newName = $state("");
  /** The row Delete now asks about. */
  let purging = $state<DroppedObject | undefined>();
  let purgeOpen = $state(false);

  const lastPart = (name: string) => nameParts(name).at(-1) ?? name;

  const KIND_LABEL: Record<DroppedKind, () => string> = {
    catalog: m.kindCatalogs,
    schema: m.kindSchemas,
    table: m.kindTables,
    view: m.kindViews,
    metric_view: m.kindMetricViews,
    function: m.kindFunctions,
    volume: m.kindVolumes,
    registered_model: m.kindModels,
  };

  const FOLDERS: ReadonlySet<DroppedKind> = new Set(["catalog", "schema"]);
  const here = $derived(resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" }));
  /** The address of this page with these filters (resolved, so links and `goto` agree). */
  const filterHref = (next: DroppedFilters & { name?: string }) => here + droppedSearch(next);

  function setKind(kind: string) {
    const k = DROPPED_KINDS.find((x) => x === kind);
    void goto(filterHref({ ...filters, kind: k }), { replace: true });
  }

  async function refresh() {
    await client.invalidateQueries({ queryKey: ["w", ws] });
  }

  function brought(back: UndropAnswer) {
    const name = back.full_name;
    done = {
      text:
        back.restored_children > 0 ? m.undropDoneWith({ name, count: back.restored_children }) : m.undropDone({ name }),
      path: nameParts(name).map(encodeURIComponent).join("/"),
      note: back.expired_children > 0 ? m.undropExpired({ count: back.expired_children }) : undefined,
    };
  }

  async function bringBack(item: DroppedObject, asName?: string) {
    busy = item.id;
    delete refused[item.id];
    try {
      brought(await undrop(ws, item, asName));
      renameOpen = false;
      await refresh();
    } catch (e) {
      const why = e instanceof ApiError ? undropRefusal(e) : "other";
      if (why === "name_taken" && asName === undefined) {
        newName = lastPart(item.name);
        renaming = item;
        renameOpen = true;
        return;
      }
      renameOpen = false;
      refused[item.id] =
        why === "gone"
          ? m.undropGone()
          : why === "name_taken"
            ? m.undropNameTaken()
            : why === "parent_dropped"
              ? m.undropParentDropped()
              : why === "forbidden"
                ? m.undropForbidden()
                : e instanceof Error
                  ? e.message
                  : String(e);
      if (why === "gone") await refresh();
    } finally {
      busy = undefined;
    }
  }

  function gone(name: string, answer: PurgeAnswer) {
    done = {
      text: answer.purged_rows > 1 ? m.purgeDoneRows({ name, count: answer.purged_rows }) : m.purgeDone({ name }),
      note: answer.purged_bytes > 0 ? m.purgeFreeing({ size: dataBytes(answer.purged_bytes, locale()) }) : undefined,
    };
  }

  async function purgeNow(item: DroppedObject) {
    busy = item.id;
    delete refused[item.id];
    try {
      gone(item.name, await purge(ws, item));
      purgeOpen = false;
      await refresh();
    } catch (e) {
      purgeOpen = false;
      const why = e instanceof ApiError ? purgeRefusal(e) : "other";
      if (why === "gone") {
        // The list read again no longer has the row, so the status line says it, not the row.
        done = { text: m.purgeGone({ name: item.name }) };
        await refresh();
        return;
      }
      refused[item.id] =
        why === "forbidden"
          ? m.purgeForbidden()
          : why === "too_large"
            ? m.purgeTooLarge()
            : e instanceof Error
              ? e.message
              : String(e);
    } finally {
      busy = undefined;
    }
  }
</script>

<div class="k-page">
  <PageHead title={m.deletedTitle()} lead={m.deletedIntro({ days: String(retention) })}>
    {#snippet help()}{m.deletedRules()}{/snippet}
  </PageHead>
  <div class="d-filters">
    <div class="k-field">
      <label for="deleted-kind">{m.deletedKind()}</label>
      <span class="k-select-wrap">
        <select
          id="deleted-kind"
          class="k-select"
          value={filters.kind ?? ""}
          onchange={(e) => setKind(e.currentTarget.value)}
        >
          <option value="">{m.deletedKindAll()}</option>
          {#each DROPPED_KINDS as k (k)}<option value={k}>{KIND_LABEL[k]()}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </div>
    {#if filters.within || filters.parent}
      <p class="d-within">
        <span>{inside ? m.deletedWithin({ name: inside }) : m.deletedWithinSome()}</span>
        <a href={filterHref({ kind: filters.kind })}>{m.deletedShowAll()}</a>
      </p>
    {/if}
  </div>
  {#if done}
    <div class="k-callout k-callout--plain" role="status">
      <Icon name="check" />
      <span>{done.text}</span>
      {#if done.path}<a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: done.path })}>{m.openIt()}</a>{/if}
      {#if done.note}<span>{done.note}</span>{/if}
    </div>
  {/if}
  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if groups.length === 0 && !list.hasNextPage && filtered}
    <Empty
      title={m.deletedNoMatchTitle()}
      body={m.deletedNoMatchBody({ days: String(retention) })}
      icon="hist"
      heading={2}
    >
      {#snippet actions()}<a class="k-btn" href={here}>{m.deletedShowAll()}</a>{/snippet}
    </Empty>
  {:else if groups.length === 0 && !list.hasNextPage}
    <Empty title={m.deletedEmptyTitle()} body={m.deletedEmptyBody()} icon="hist" heading={2} />
  {:else}
    <ul class="k-rows d-list" aria-label={m.deletedTitle()}>
      {#each groups as g (g.item.id)}
        {@const at = when.format(new Date(g.item.dropped_at))}
        <li>
          <div class="main">
            <strong>{g.item.name}</strong>
            <div class="meta">
              <span>{g.item.kind}</span>
              <span>
                {g.item.dropped_by_name
                  ? m.deletedDroppedBy({ when: at, who: g.item.dropped_by_name })
                  : m.deletedDroppedUnknown({ when: at })}
              </span>
              <span>{m.deletedDaysLeft({ count: daysLeft(g.item.purge_after) })}</span>
              {#if FOLDERS.has(g.item.kind) && g.item.children > 0}
                <!-- The tree dropped with a schema or catalog, on its own: the server's count, which holds rows
                 another filter may hide here. -->
                <a href={filterHref({ within: g.item.id, name: g.item.name })}>
                  {m.deletedWith({ count: g.item.children })}
                </a>
              {:else if g.children.length > 0}
                <span>{m.deletedWith({ count: g.children.length })}</span>
              {/if}
            </div>
          </div>
          <div class="actions">
            <button
              type="button"
              class="k-btn"
              disabled={busy !== undefined || g.item.parent_dropped}
              onclick={() => bringBack(g.item)}
            >
              {m.undrop()}
            </button>
            <button
              type="button"
              class="k-btn"
              disabled={busy !== undefined}
              onclick={() => {
                purging = g.item;
                purgeOpen = true;
              }}
            >
              {m.purge()}
            </button>
          </div>
          {#if refused[g.item.id]}
            <p role="alert">{refused[g.item.id]}</p>
          {:else if g.item.parent_dropped}
            <p>{m.undropParentDropped()}</p>
          {/if}
        </li>
      {/each}
    </ul>
    <div class="d-more"><More {list} label={m.deletedMore()} /></div>
  {/if}
</div>

{#if renaming}
  {@const item = renaming}
  <Confirm
    bind:open={renameOpen}
    title={m.undropAsTitle()}
    action={m.undropAsAction()}
    busy={busy !== undefined || newName.trim() === "" || newName.trim() === lastPart(item.name)}
    onconfirm={() => bringBack(item, newName.trim())}
  >
    <p>{m.undropAsBody({ name: item.name, kind: item.kind })}</p>
    <div class="k-field">
      <label for="undrop-as">{m.undropAsLabel()}</label>
      <input id="undrop-as" class="k-input mono" bind:value={newName} autocomplete="off" spellcheck="false" />
    </div>
  </Confirm>
{/if}

{#if purging}
  {@const item = purging}
  <Confirm
    bind:open={purgeOpen}
    danger
    title={m.purgeTitle({ name: item.name })}
    action={m.purgeAction()}
    busy={busy !== undefined}
    onconfirm={() => purgeNow(item)}
  >
    <p>
      {m.purgeRows({ count: item.purge_rows })}
      {#if item.purge_bytes > 0}{m.purgeSize({ size: dataBytes(item.purge_bytes, locale()) })}{/if}
    </p>
    <p>{FOLDERS.has(item.kind) ? m.purgeFolderBody() : m.purgeBody()}</p>
  </Confirm>
{/if}

<style>
  .d-filters {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-4);
    align-items: end;
  }
  .d-list {
    margin-top: var(--space-4);
  }
  .d-list p {
    flex-basis: 100%;
    margin: 0;
  }
  .d-more {
    margin: var(--space-3) 0 0;
  }
  .d-within {
    display: flex;
    gap: var(--space-2);
    margin: 0;
  }
</style>
