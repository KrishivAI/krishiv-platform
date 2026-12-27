<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Access requests tab of the Access page: who asks for access to what the caller manages, to approve or to decline, and
     the caller's own requests with their state. The server answers both in one list, newest first. An answered row
     stays with its result until the list is read again, and a request that came later waits behind a button, so no row
     moves under the pointer. -->
<script lang="ts">
  import { tick } from "svelte";
  import {
    createInfiniteQuery,
    createMutation,
    createQuery,
    useQueryClient,
    type InfiniteData,
  } from "@tanstack/svelte-query";
  import { nameOf } from "#lib/access/name.ts";
  import { ago } from "#lib/ago.ts";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/requests.ts";
  import { meQuery } from "#lib/session.ts";
  import { askedLevel, kindOf, requestLevels, verbsOf, type Level } from "#lib/share/levels.ts";
  import { kindName, levelWord } from "#lib/share/words.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { isNewer, newest, waiting } from "./list.ts";
  import { approve, decline, requestsKey, requestsQuery, type AccessRequest } from "./queries.ts";

  /** The page mounts the list anew for another workspace. */
  let { ws }: { ws: string } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const me = createQuery(meQuery);
  const list = createInfiniteQuery(() => requestsQuery(ws));
  const all = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  /** The server stopped looking before the end, and gives no next page. */
  const truncated = $derived(list.data?.pages.at(-1)?.truncated === true);
  const mine = $derived(all.filter((r) => r.requester.id === me.data?.id));

  /** What came of an answer: the words of a given one, for as long as the read it was given on stands, or the refusal. */
  type Result = { said: string; read: number } | { error: unknown; request: AccessRequest };
  let results = $state.raw<Record<string, Result | undefined>>({});
  const said = (r: AccessRequest): string | undefined => {
    const result = results[r.id];
    return result && "said" in result && result.read === list.dataUpdatedAt ? result.said : undefined;
  };
  const refusal = (r: AccessRequest): { error: unknown } | undefined => {
    const result = results[r.id];
    return result && "error" in result ? result : undefined;
  };

  const open = $derived(me.data ? waiting(all, me.data.id) : []);
  /** The newest request on screen; what came after it is counted on the button. */
  let upTo = $state(0);
  /** Refused answers to requests that the list no longer has: the reason stays to be read, without buttons. */
  const gone = $derived(
    Object.values(results)
      .flatMap((x) => (x && "error" in x ? [x.request] : []))
      .filter((r) => !all.some((a) => a.id === r.id))
      .map((r) => ({ ...r, state: "gone" })),
  );
  const rows = $derived(
    [
      ...all.filter(
        (r) => !isNewer(r, upTo) && (open.includes(r) || said(r) !== undefined || refusal(r) !== undefined),
      ),
      ...gone,
      // Ties go by id: a row that changes places loses the focus.
    ].sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at) || a.id.localeCompare(b.id)),
  );
  const later = $derived(open.filter((r) => isNewer(r, upTo)));
  // Nothing is on screen that could move: the first read, or a request that comes to an empty list.
  $effect(() => {
    if (rows.length === 0 && later.length > 0) upTo = newest(later);
  });

  /** The level asked for, if it may be given here. */
  const levelFor = (r: AccessRequest): Level | undefined =>
    requestLevels(r.object).find((l) => l === askedLevel(r.object, r.verbs));
  /** The verbs asked for are none of the levels on offer: the person answering picks one, nothing is assumed. */
  const mustPick = (r: AccessRequest): boolean => requestLevels(r.object).length > 0 && !levelFor(r);
  const access = (r: AccessRequest): string => {
    const level = askedLevel(r.object, r.verbs);
    return level ? levelWord(level) : r.verbs.join(", ");
  };
  /** The states this console has words for; a newer server may send another, shown as it is. */
  const STATES: ReadonlyMap<string, () => string> = new Map([
    ["open", m.stateOpen],
    ["approved", m.stateApproved],
    ["declined", m.stateDeclined],
    ["withdrawn", m.stateWithdrawn],
  ]);

  let heading = $state<HTMLHeadingElement>();
  const rowOf = (r: AccessRequest): HTMLElement | null => document.getElementById(`${id}-${r.id}`);
  /** The focus goes on from an answered row to the next one's first button, unless the person has moved it already. */
  function onward(r: AccessRequest) {
    const row = rowOf(r);
    if (document.activeElement !== document.body && !row?.contains(document.activeElement)) return;
    let next = row?.nextElementSibling;
    while (next && !next.querySelector("button")) next = next.nextElementSibling;
    (next?.querySelector("button") ?? heading)?.focus();
  }

  /** Set at once: `isPending` turns true a moment later, and a double click would answer twice. */
  let busy = false;
  type Answer = { request: AccessRequest; level: Level | undefined; yes: boolean };
  type Pages = InfiniteData<{ items: AccessRequest[] }, string>;
  const answer = createMutation(() => ({
    mutationFn: ({ request: r, level, yes }: Answer) =>
      yes ? approve(ws, r.id, level ? [...verbsOf(kindOf(r.object), level)] : r.verbs) : decline(ws, r.id),
    onMutate: ({ request: r }) => {
      results = { ...results, [r.id]: undefined };
    },
    onSuccess: async (_, { request: r, level, yes }) => {
      // A read that began before the answer would bring the request back as open.
      await client.cancelQueries({ queryKey: requestsKey(ws) });
      const read = list.dataUpdatedAt;
      const words = { who: nameOf(r.requester), name: r.name };
      const text = yes ? m.approved({ ...words, level: level ? levelWord(level) : access(r) }) : m.declined(words);
      results = { ...results, [r.id]: { said: text, read } };
      const state = yes ? "approved" : "declined";
      client.setQueryData<Pages>(
        requestsKey(ws),
        (old) =>
          old && {
            ...old,
            pages: old.pages.map((p) => ({ ...p, items: p.items.map((x) => (x.id === r.id ? { ...x, state } : x)) })),
          },
        { updatedAt: read },
      );
      if (yes) void client.invalidateQueries({ queryKey: ["w", ws, "grant"] });
      onward(r);
      await tick();
    },
    onError: async (error, { request: r }) => {
      results = { ...results, [r.id]: { error, request: r } };
      await tick();
      rowOf(r)?.querySelector<HTMLElement>("[data-refusal]")?.focus();
      // Somebody else may have answered the request.
      if (error instanceof ApiError && error.status === 409)
        await client.invalidateQueries({ queryKey: requestsKey(ws) });
    },
    onSettled: () => {
      busy = false;
    },
  }));
  const send = (request: AccessRequest, yes: boolean, level?: Level) => {
    if (busy || (yes && !level && mustPick(request))) return;
    busy = true;
    answer.mutate({ request, level, yes });
  };
  const spoken = $derived(answer.isSuccess ? said(answer.variables.request) : undefined);
</script>

{#snippet none(title: string)}
  {#if list.hasNextPage || truncated}<p class="muted">{m.soFar()}</p>{:else}<Empty
      {title}
      icon="users"
      heading={3}
    />{/if}
{/snippet}
{#snippet about(r: AccessRequest)}
  <p class="muted">
    {kindName(kindOf(r.object))} · <time datetime={r.created_at}>{ago(r.created_at)}</time>
  </p>
  {#if r.message}<p class="message">{m.quoted({ message: r.message })}</p>{/if}
{/snippet}

<p role="status" class="sr-only">{spoken ?? ""}</p>
{#if list.isPending || me.isPending}
  <Loading lines={4} />
{:else if me.isError}
  <ErrorState read error={me.error} onRetry={() => me.refetch()} />
{:else if list.isLoadingError}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{:else}
  <section aria-labelledby="{id}-a">
    <div class="head">
      <h2 id="{id}-a" tabindex="-1" bind:this={heading}>{m.toAnswer()}</h2>
      {#if rows.length > 0 && later.length > 0}
        <button
          type="button"
          class="k-btn k-btn--sm"
          onclick={() => {
            upTo = newest(later);
            heading?.focus();
          }}
        >
          {m.newer({ n: later.length })}
        </button>
      {/if}
    </div>
    {#if rows.length > 0}
      <ul class="rows">
        {#each rows as r (r.id)}
          {@const words = { who: nameOf(r.requester), name: r.name }}
          {@const refused = refusal(r)}
          <li id="{id}-{r.id}">
            <div class="what">
              <h3>{m.asks({ ...words, level: access(r) })}</h3>
              {@render about(r)}
              {#if refused}
                <div tabindex="-1" data-refusal><ErrorState error={refused.error} title={m.answerFailed(words)} /></div>
              {/if}
            </div>
            {#if said(r) !== undefined}
              <p class="result"><Icon name="check" small /> {said(r)}</p>
            {:else if r.state === "open"}
              <div class="a-actions">
                <button type="button" class="k-btn" aria-label={m.declineFor(words)} onclick={() => send(r, false)}>
                  {m.decline()}
                </button>
                <button
                  type="button"
                  class="k-btn k-btn--primary"
                  aria-label={m.approveFor(words)}
                  disabled={mustPick(r)}
                  onclick={() => send(r, true)}
                >
                  {m.approve()}
                </button>
                {#if requestLevels(r.object).some((l) => l !== levelFor(r))}
                  <MoreMenu name={m.requestOf(words)}>
                    {#snippet items(close)}
                      {#each requestLevels(r.object).filter((l) => l !== levelFor(r)) as l (l)}
                        <button
                          role="menuitem"
                          onclick={() => {
                            close();
                            send(r, true, l);
                          }}
                        >
                          {m.approveAs({ level: levelWord(l) })}
                        </button>
                      {/each}
                    {/snippet}
                  </MoreMenu>
                {/if}
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {:else}{@render none(m.toAnswerNone())}{/if}
  </section>
  <section aria-labelledby="{id}-s">
    <div class="head"><h2 id="{id}-s">{m.sent()}</h2></div>
    {#if mine.length > 0}
      <ul class="rows">
        {#each mine as r (r.id)}
          <li>
            <div class="what">
              <h3>{m.asked({ level: access(r), name: r.name })}</h3>
              {@render about(r)}
            </div>
            <p class="result">
              <span class="k-badge k-badge--nodot" class:k-badge--ok={r.state === "approved"}>
                {STATES.get(r.state)?.() ?? r.state}
              </span>
              {#if r.decided_by}<span class="muted">{m.decidedBy({ who: nameOf(r.decided_by) })}</span>{/if}
            </p>
          </li>
        {/each}
      </ul>
    {:else}{@render none(m.sentNone())}{/if}
  </section>
  {#if truncated}
    <div class="k-callout k-callout--plain">
      <Icon name="info" />
      <p>{m.truncated()}</p>
    </div>
  {/if}
  <More {list} label={m.more()} />
{/if}

<style>
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    margin-block-end: var(--space-2);
  }
  .rows {
    margin: 0;
    padding: 0;
    list-style: none;
    border-block-start: 1px solid var(--border);
  }
  li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-4);
    padding-block: var(--space-3);
    border-block-end: 1px solid var(--border);
  }
  .what {
    display: grid;
    flex: 1 1 0;
    gap: 2px;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  h3 {
    font-size: inherit;
    line-height: inherit;
  }
  p {
    margin: 0;
  }
  .a-actions {
    flex: none;
    flex-wrap: nowrap;
  }
  .result {
    display: flex;
    flex: 0 1 auto;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1) var(--space-2);
    max-width: 24rem;
    overflow-wrap: anywhere;
  }
  /* On a phone the buttons go below the words, both in view and tall enough for a finger. */
  @media (max-width: 767px) {
    li {
      flex-direction: column;
      align-items: stretch;
    }
    .what {
      flex: none;
    }
    .a-actions > .k-btn {
      flex: 1;
      min-height: var(--ctl-h-touch);
    }
  }
</style>
