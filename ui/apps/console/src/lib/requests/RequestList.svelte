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
  import { resolve } from "$app/paths";
  import { nameOf } from "#lib/access/name.ts";
  import { ago } from "#lib/ago.ts";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/requests.ts";
  import { meQuery } from "#lib/session.ts";
  import { askedLevel, kindOf, requestLevels, verbsOf, type Level } from "#lib/share/levels.ts";
  import { kindName, levelWord, pageOf } from "#lib/share/words.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { isNewer, newest, waiting } from "./list.ts";
  import { approve, decline, requestsKey, requestsQuery, type AccessRequest } from "./queries.ts";

  interface Props {
    /** The page mounts the list anew for another workspace. */
    ws: string;
    /** The caller may open the page of a person: the names are links. */
    people?: boolean;
  }
  let { ws, people = false }: Props = $props();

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
      const toRefusal = () => rowOf(r)?.querySelector<HTMLElement>("[data-refusal]")?.focus();
      toRefusal();
      // Somebody else may have answered the request.
      if (!(error instanceof ApiError && error.status === 409)) return;
      await client.invalidateQueries({ queryKey: requestsKey(ws) });
      await tick();
      // The new read may have moved the row, which takes the focus off it.
      if (document.activeElement === document.body) toRefusal();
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
{#snippet wanted(r: AccessRequest)}
  {@const href = pageOf(ws, kindOf(r.object), r.name)}
  <span class="muted">{access(r)}</span>
  {#if href}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved in `pageOf` -->
    <a class="object" {href}>{r.name}</a>
  {:else}<b class="object">{r.name}</b>{/if}
  <span class="kind muted">{kindName(kindOf(r.object))}</span>
{/snippet}
{#snippet asked(r: AccessRequest)}<time datetime={r.created_at}>{ago(r.created_at)}</time>{/snippet}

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
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--rows" aria-labelledby="{id}-a">
          <thead>
            <tr>
              <th scope="col">{m.who()}</th>
              <th scope="col">{m.wants()}</th>
              <th scope="col">{m.because()}</th>
              <th scope="col">{m.askedAt()}</th>
              <th scope="col"><span class="sr-only">{m.actions()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each rows as r (r.id)}
              {@const words = { who: nameOf(r.requester), name: r.name }}
              {@const refused = refusal(r)}
              <tr id="{id}-{r.id}">
                <td class="lead">
                  {#if people}
                    <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: r.requester.id })}>
                      {words.who}
                    </a>
                  {:else}{words.who}{/if}
                </td>
                <td class="wants">
                  {@render wanted(r)}
                  {#if refused}
                    <div tabindex="-1" data-refusal>
                      <ErrorState error={refused.error} title={m.answerFailed(words)} />
                    </div>
                  {/if}
                </td>
                <td class="because">
                  {#if r.message}{m.quoted({ message: r.message })}{/if}
                </td>
                <td class="when">{@render asked(r)}</td>
                <td class="acts">
                  {#if said(r) !== undefined}
                    <p class="result"><Icon name="check" small /> {said(r)}</p>
                  {:else if r.state === "open"}
                    <div class="a-actions">
                      <button
                        type="button"
                        class="k-btn k-btn--sm"
                        aria-label={m.declineFor(words)}
                        onclick={() => send(r, false)}
                      >
                        {m.decline()}
                      </button>
                      <button
                        type="button"
                        class="k-btn k-btn--sm k-btn--primary"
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
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}{@render none(m.toAnswerNone())}{/if}
  </section>
  <section aria-labelledby="{id}-s">
    <div class="head"><h2 id="{id}-s">{m.sent()}</h2></div>
    {#if mine.length > 0}
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--rows" aria-labelledby="{id}-s">
          <thead>
            <tr>
              <th scope="col">{m.wanted()}</th>
              <th scope="col">{m.state()}</th>
              <th scope="col">{m.because()}</th>
              <th scope="col">{m.askedAt()}</th>
              <th scope="col">{m.by()}</th>
            </tr>
          </thead>
          <tbody>
            {#each mine as r (r.id)}
              <tr>
                <td class="lead wants">{@render wanted(r)}</td>
                <td class="state">
                  <span class="k-badge" class:k-badge--ok={r.state === "approved"}>
                    {STATES.get(r.state)?.() ?? r.state}
                  </span>
                </td>
                <td class="because">
                  {#if r.message}{m.quoted({ message: r.message })}{/if}
                </td>
                <td class="when">{@render asked(r)}</td>
                <td data-label={r.decided_by ? m.by() : undefined}>{r.decided_by ? nameOf(r.decided_by) : ""}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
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
  section + section {
    margin-block-start: var(--space-6);
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    margin-block-end: var(--space-2);
  }
  .wants,
  .because {
    overflow-wrap: anywhere;
  }
  /* Each part wraps as a block of its own: a long one never runs over the next. */
  .wants > :is(span, a, b) {
    display: inline-block;
  }
  .object {
    font-weight: 600;
  }
  .kind {
    font-size: 12px;
  }
  .because,
  .when {
    color: var(--muted);
  }
  p {
    margin: 0;
  }
  .a-actions {
    flex-wrap: nowrap;
    justify-content: flex-end;
  }
  .result {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow-wrap: anywhere;
  }
  @media (min-width: 768px) {
    .when {
      white-space: nowrap;
    }
    .result {
      max-width: 24rem;
    }
  }
  /* On a phone the buttons go below the words, both in view and tall enough for a finger. */
  @media (max-width: 767px) {
    .k-grid--rows tbody tr {
      padding-inline-end: 14px;
    }
    .k-grid--rows tbody td.acts {
      position: static;
      transform: none;
      flex: 1 0 100%;
      width: 100%;
    }
    .a-actions {
      flex: 1;
      margin-block: var(--space-2) 4px;
    }
    .a-actions > .k-btn {
      flex: 1;
      min-height: var(--ctl-h-touch);
    }
  }
</style>
