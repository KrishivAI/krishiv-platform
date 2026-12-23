<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Access requests: those on what the caller manages, to approve at a level or to decline, and the caller's own with
     their state. The server answers both in one list. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { endText } from "#lib/access/ends.ts";
  import { nameOf } from "#lib/access/model.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/requests.ts";
  import * as sh from "#lib/i18n/gen/share.ts";
  import { meQuery } from "#lib/session.ts";
  import { askedLevel, kindOf, requestLevels, verbsOf, type Level } from "#lib/share/levels.ts";
  import { kindName, levelWord } from "#lib/share/words.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { approve, decline, requestsKey, requestsQuery, type AccessRequest } from "./queries.ts";

  const id = $props.id();
  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const me = createQuery(meQuery);
  const list = createInfiniteQuery(() => requestsQuery(ws));
  const all = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  /** The server stopped looking before the end, and gives no next page. */
  const truncated = $derived(list.data?.pages.at(-1)?.truncated === true);
  const sent = $derived(all.filter((r) => r.requester.id === me.data?.id));
  const toAnswer = $derived(all.filter((r) => r.requester.id !== me.data?.id && r.state === "open"));

  /** The level picked for a request; until then the one that was asked for, if it may be given here. */
  let picked = $state<Record<string, Level | undefined>>({});
  const levelFor = (r: AccessRequest): Level | undefined =>
    picked[r.id] ?? requestLevels(r.object).find((l) => l === askedLevel(r.object, r.verbs));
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

  let said = $state("");
  let heading = $state<HTMLHeadingElement>();
  /** Set at once: `isPending` turns true a moment later, and a double click would answer twice. */
  let busy = false;
  type Answer = { ws: string; request: AccessRequest; level: Level | undefined; yes: boolean };
  const answer = createMutation(() => ({
    mutationFn: ({ ws: at, request: r, level, yes }: Answer) =>
      // A kind without levels to ask for, or one this console does not know, is given what was asked for, which the row shows.
      yes ? approve(at, r.id, level ? [...verbsOf(kindOf(r.object), level)] : r.verbs) : decline(at, r.id),
    onMutate: () => (said = ""),
    onSuccess: (_, { ws: at, request: r, level, yes }) => {
      const words = { who: nameOf(r.requester), name: r.name };
      said = yes ? m.approved({ ...words, level: level ? levelWord(level) : access(r) }) : m.declined(words);
      // The row and its focused button are about to go.
      heading?.focus();
      if (yes) void client.invalidateQueries({ queryKey: ["w", at, "grant"] });
    },
    // After a refusal too: somebody else may have answered the request.
    onSettled: (_data, _error, { ws: at }) => {
      busy = false;
      return client.invalidateQueries({ queryKey: requestsKey(at) });
    },
  }));
  const send = (request: AccessRequest, yes: boolean) => {
    if (busy || (yes && mustPick(request))) return;
    busy = true;
    answer.mutate({ ws, request, level: levelFor(request), yes });
  };
  const failed = $derived(answer.isError ? answer.variables.request : undefined);
</script>

{#snippet item(r: AccessRequest)}
  <td class="lead">{r.name} <span class="muted">{kindName(kindOf(r.object))}</span></td>
{/snippet}
{#snippet none(title: string, body: string)}
  {#if list.hasNextPage || truncated}<p class="muted">{m.soFar()}</p>{:else}<Empty {title} {body} icon="users" />{/if}
{/snippet}

<svelte:head><title>{sh.requests()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{sh.requests()}</h1>
      <p class="muted">{m.listIntro({ ws })}</p>
    </div>
  </div>
  <nav class="row places" aria-label={sh.listPlaces()}>
    <a href={resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" })}>{sh.listFiles()}</a>
    <a href={resolve("/(app)/w/[ws]/files/shared-with-me", { ws })}>{sh.withMe()}</a>
    <a href={resolve("/(app)/w/[ws]/files/shared-by-me", { ws })}>{sh.byMe()}</a>
    <a href={resolve("/(app)/w/[ws]/files/access-requests", { ws })} aria-current="page">{sh.requests()}</a>
  </nav>
  <p role="status" class="said">{said}</p>
  {#if failed}
    <!-- The button lost the focus while it was off, and its row may go. -->
    <div tabindex="-1" {@attach (node: HTMLElement) => node.focus()}>
      <ErrorState error={answer.error} title={m.answerFailed({ who: nameOf(failed.requester), name: failed.name })} />
    </div>
  {/if}
  {#if list.isPending || me.isPending}
    <Loading lines={4} />
  {:else if me.isError}
    <ErrorState read error={me.error} onRetry={() => me.refetch()} />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else}
    <section>
      <h2 id="{id}-a" tabindex="-1" bind:this={heading}>{m.toAnswer()}</h2>
      {#if toAnswer.length > 0}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-labelledby="{id}-a">
          <table class="k-grid k-grid--cards answers">
            <thead>
              <tr>
                <th scope="col">{m.colName()}</th>
                <th scope="col">{m.colWho()}</th>
                <th scope="col">{m.colAsked()}</th>
                <th scope="col">{m.colAt()}</th>
                <th scope="col">{m.colAnswer()}</th>
              </tr>
            </thead>
            <tbody>
              {#each toAnswer as r (r.id)}
                {@const words = { who: nameOf(r.requester), name: r.name }}
                <tr>
                  {@render item(r)}
                  <td class="wraps" data-label={m.colWho()}>{words.who}</td>
                  <td class="wraps" data-label={m.colAsked()}>
                    <span>
                      {access(r)}
                      {#if r.message}<span class="muted message">{r.message}</span>{/if}
                    </span>
                  </td>
                  <td data-label={m.colAt()}><time datetime={r.created_at}>{endText(r.created_at)}</time></td>
                  <td data-label={m.colAnswer()}>
                    <span class="row answer">
                      {#if requestLevels(r.object).length > 0}
                        <span class="k-select-wrap">
                          <select
                            class="k-select"
                            aria-label={m.levelFor(words)}
                            value={levelFor(r) ?? ""}
                            onchange={(e) => {
                              const to = requestLevels(r.object).find((l) => l === e.currentTarget.value);
                              if (to) picked[r.id] = to;
                            }}
                          >
                            {#if mustPick(r)}<option value="" disabled>{m.pickLevel()}</option>{/if}
                            {#each requestLevels(r.object) as l (l)}<option value={l}>{levelWord(l)}</option>{/each}
                          </select><Icon name="cd" small />
                        </span>
                      {/if}
                      <button
                        type="button"
                        class="k-btn k-btn--sm"
                        aria-label={m.approveFor(words)}
                        disabled={answer.isPending || mustPick(r)}
                        onclick={() => send(r, true)}
                      >
                        {m.approve()}
                      </button>
                      <button
                        type="button"
                        class="k-btn k-btn--sm"
                        aria-label={m.declineFor(words)}
                        disabled={answer.isPending}
                        onclick={() => send(r, false)}
                      >
                        {m.decline()}
                      </button>
                    </span>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}{@render none(m.toAnswerNone(), m.toAnswerNoneBody())}{/if}
    </section>
    <section>
      <h2 id="{id}-s">{m.sent()}</h2>
      {#if sent.length > 0}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-labelledby="{id}-s">
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th scope="col">{m.colName()}</th>
                <th scope="col">{m.colAsked()}</th>
                <th scope="col">{m.colAt()}</th>
                <th scope="col">{m.colState()}</th>
              </tr>
            </thead>
            <tbody>
              {#each sent as r (r.id)}
                <tr>
                  {@render item(r)}
                  <td data-label={m.colAsked()}>{access(r)}</td>
                  <td data-label={m.colAt()}><time datetime={r.created_at}>{endText(r.created_at)}</time></td>
                  <td class="wraps" data-label={m.colState()}>
                    <span class="row">
                      <span class="k-badge k-badge--nodot" class:k-badge--ok={r.state === "approved"}>
                        {STATES.get(r.state)?.() ?? r.state}
                      </span>
                      {#if r.decided_by}<span class="muted">{m.decidedBy({ who: nameOf(r.decided_by) })}</span>{/if}
                    </span>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}{@render none(m.sentNone(), m.sentNoneBody())}{/if}
    </section>
    {#if truncated}
      <div class="k-callout k-callout--plain">
        <Icon name="info" />
        <p>{m.truncated()}</p>
      </div>
    {/if}
    <More {list} label={m.more()} />
  {/if}
</div>

<style>
  .places a {
    padding-block: var(--space-1);
  }
  section {
    container-type: inline-size;
    margin-block-start: var(--space-4);
  }
  .said:empty {
    margin: 0;
  }
  .wraps {
    white-space: normal;
  }
  h2 {
    margin-block-end: var(--space-2);
  }
  .message {
    display: block;
    overflow-wrap: anywhere;
  }
  td .row {
    padding-block: var(--space-1);
  }
  @container (min-width: 1101px) {
    .answer {
      flex-wrap: nowrap;
    }
    .answer .k-select-wrap {
      flex: none;
    }
  }
  /* The answer's controls do not fit a narrow list: up to 1100 px of its own width (the sidebar may be open or not) it
     is cards, as `.k-grid--cards` makes it on a phone (the same rules, ui.css). */
  @container (max-width: 1100px) {
    .answers thead,
    .answers thead th {
      position: absolute;
      width: 1px;
      height: 1px;
      padding: 0;
      overflow: hidden;
      clip: rect(0 0 0 0);
      white-space: nowrap;
    }
    .answers,
    .answers tbody,
    .answers tr,
    .answers td {
      display: block;
      width: 100%;
    }
    .answers tr {
      padding: 12px 14px;
      border-bottom: 1px solid var(--border);
    }
    .answers tbody tr:last-child {
      border-bottom: 0;
    }
    .answers td {
      height: auto;
      border: 0;
      padding: 2px 0;
      white-space: normal;
      display: flex;
      gap: 12px;
      justify-content: space-between;
      text-align: right;
    }
    .answers td::before {
      content: attr(data-label);
      color: var(--muted);
      font: 500 13px/20px var(--font-text);
      text-align: left;
    }
    .answers td.lead {
      display: block;
      text-align: left;
      padding-bottom: 6px;
    }
    .answers td.lead::before {
      display: none;
    }
  }
</style>
