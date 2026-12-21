<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The History panel of an editable object: its kept versions, newest first, with who saved each and when; what the
     chosen one changed, or how it differs from the current one; and Restore, which saves it as a new version. The
     object's page gives the calls (`calls`), the words for a change's path (`nameOf`) and what to read again. -->
<script lang="ts">
  import "./history.css";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/history.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { linesOf, pairOf, type Against, type Change, type HistoryCalls, type KeptVersion } from "./model.ts";

  let {
    id,
    objectKey,
    version,
    mayRestore,
    calls,
    nameOf,
    onSaved,
    onClose,
  }: {
    /** The panel's element id, for the button that opens it. */
    id: string;
    /** The query key of the object; the panel's own reads start with it. */
    objectKey: readonly unknown[];
    /** The object's `version` as the page has it: what Restore is sent with. */
    version: number;
    /** Whether the person may change the object; without it the panel only shows. */
    mayRestore: boolean;
    calls: HistoryCalls;
    /** A change's path in words. */
    nameOf: (path: string) => string;
    /** Reads the object again: it was restored, or somebody else saved it. */
    onSaved: () => Promise<unknown>;
    onClose: () => void;
  } = $props();

  const me = createQuery(() => meQuery());
  const list = createInfiniteQuery(() => ({
    queryKey: [...objectKey, "versions", version] as const,
    queryFn: ({ pageParam }: { pageParam: string | undefined }) => calls.versions(pageParam),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
    placeholderData: (before) => before,
  }));
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const newest = $derived(shown[0]?.number ?? 0);
  let picked = $state<number>();
  const chosen = $derived(shown.find((v) => v.number === picked) ?? shown[0]);
  let against = $state<Against>("before");
  const pair = $derived(chosen ? pairOf(chosen.number, newest, chosen.number === newest ? "before" : against) : null);
  // A save within a minute of one's last replaces that version and keeps its number, so the object's version is part
  // of the key.
  const diff = createQuery(() => ({
    queryKey: [...objectKey, "diff", version, pair?.from, pair?.to] as const,
    queryFn: () => calls.diff(pair?.from ?? 0, pair?.to ?? 0),
    enabled: pair !== null && !list.isPlaceholderData,
    staleTime: Infinity,
  }));

  let restoring = $state(false);
  let error = $state<unknown>();
  let detail = $state<HTMLElement>();
  let restored = $state<string>();
  const stale = $derived(error instanceof ApiError && error.status === 412);

  const when = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );
  const who = ({ author }: KeptVersion) =>
    author.kind === "person" && author.id === me.data?.id ? m.you() : author.name;
  const KINDS: Readonly<Record<string, () => string>> = {
    added: m.added,
    removed: m.removed,
    changed: m.changed,
    moved: m.moved,
  };
  const kindText = (c: Change) => KINDS[c.kind]?.() ?? c.kind;

  function pick(v: KeptVersion): void {
    picked = v.number;
    error = restored = undefined;
    // Beside the list on a wide panel, below it on a narrow one: what was picked is brought into view.
    const top = detail?.getBoundingClientRect().top ?? 0;
    if (top < 0 || top > window.innerHeight - 160) detail?.scrollIntoView({ block: "start" });
  }

  async function restore(v: KeptVersion): Promise<void> {
    restoring = true;
    error = restored = undefined;
    try {
      await calls.restore(v.number, version);
      await onSaved();
      restored = when(v.saved_at);
      picked = undefined;
      // The button that was pressed is gone: the newest version has nothing to restore.
      detail?.focus();
    } catch (e) {
      error = e;
      if (e instanceof ApiError && e.status === 412) {
        against = "newest";
        await onSaved();
      }
    } finally {
      restoring = false;
    }
  }
</script>

<section {id} class="k-panel hi" aria-labelledby="{id}-h">
  <div class="k-panel-head">
    <h2 id="{id}-h">{m.title()}</h2>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm hi-close" aria-label={m.close()} onclick={onClose}>
      <Icon name="x" small />
    </button>
  </div>
  <div class="sr-only" role="status">{restored ? m.restored({ time: restored }) : ""}</div>
  {#if list.isPending}
    <div class="k-panel-body"><Loading lines={3} /></div>
  {:else if !list.data}
    <div class="k-panel-body">
      <ErrorState read title={m.failed()} error={list.error} onRetry={() => list.refetch()} />
    </div>
  {:else if !chosen}
    <p class="k-panel-body hi-quiet">{m.none()}</p>
  {:else}
    <div class="hi-cols">
      <div class="hi-list">
        <ul aria-label={m.listLabel()}>
          {#each shown as v (v.number)}
            <li>
              <button type="button" aria-pressed={v.number === chosen.number} onclick={() => pick(v)}>
                <span class="hi-when">
                  {when(v.saved_at)}
                  {#if v.number === newest}<span class="k-badge k-badge--nodot">{m.current()}</span>{/if}
                </span>
                <span class="hi-who">{m.by({ who: who(v) })}</span>
                {#if v.note}<span class="hi-note">{v.note}</span>{/if}
              </button>
            </li>
          {/each}
        </ul>
        {#if list.isFetchNextPageError}
          <ErrorState title={m.failed()} error={list.error} onRetry={() => list.fetchNextPage()} />
        {:else if list.hasNextPage}
          <button
            type="button"
            class="k-btn k-btn--sm"
            disabled={list.isFetchingNextPage}
            onclick={() => list.fetchNextPage()}
          >
            {m.more()}
          </button>
        {/if}
      </div>
      <div
        bind:this={detail}
        class="hi-detail"
        role="group"
        tabindex="-1"
        aria-label={m.detailLabel({ time: when(chosen.saved_at) })}
      >
        {#if restored}
          <div class="k-callout k-callout--ok">
            <Icon name="check" />
            <p>{m.restored({ time: restored })}</p>
          </div>
        {:else if stale}
          <div class="k-callout k-callout--warn" role="alert">
            <Icon name="warn" />
            <div><strong>{m.staleTitle()}</strong><br />{m.staleBody()}</div>
          </div>
        {:else if error !== undefined}
          <ErrorState title={m.restoreFailed()} {error} />
        {/if}
        {#if chosen.number !== newest}
          <div class="hi-bar">
            <div class="k-seg" role="group" aria-label={m.against()}>
              <button type="button" aria-pressed={against === "before"} onclick={() => (against = "before")}>
                {m.againstBefore()}
              </button>
              <button type="button" aria-pressed={against === "newest"} onclick={() => (against = "newest")}>
                {m.againstNewest()}
              </button>
            </div>
            {#if mayRestore}
              <button type="button" class="k-btn k-btn--sm" disabled={restoring} onclick={() => restore(chosen)}>
                {restoring ? m.restoring() : m.restore()}
              </button>
              <p class="hi-quiet">{m.restoreHint()}</p>
            {/if}
          </div>
        {:else if pair}
          <p class="hi-quiet">{m.lastSave()}</p>
        {/if}
        {#if !pair}
          <p class="hi-quiet">{m.first()}</p>
        {:else if diff.isError}
          <ErrorState title={m.diffFailed()} error={diff.error} onRetry={() => diff.refetch()} />
        {:else if !diff.data}
          <Loading lines={3} />
        {:else if diff.data.changes.length === 0}
          <p class="hi-quiet">{m.same()}</p>
        {:else}
          <ul class="hi-changes">
            {#each diff.data.changes as c (c.path)}
              {@const lines = c.kind === "moved" ? [] : linesOf(c)}
              <li>
                <h3>{nameOf(c.path)} <span class="k-badge k-badge--nodot">{kindText(c)}</span></h3>
                {#if lines.length > 0}
                  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                  <pre
                    class="k-diff"
                    tabindex="0"
                    role="region"
                    aria-label={m.diffLabel({
                      name: nameOf(c.path),
                    })}>{#each lines as l, i (i)}<span class={l.kind}>{l.text}</span>{/each}</pre>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  {/if}
</section>
