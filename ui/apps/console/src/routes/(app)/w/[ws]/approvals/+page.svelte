<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Approvals: what agents asked for in this workspace, as waiting, decided and expired. What waits is
     decided in its row, in a dialog that shows the exact arguments; a row also leads to the proposal's own page. -->
<script lang="ts">
  import "#lib/approvals/approvals.css";
  import "#lib/people/people.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import type Decide from "#lib/approvals/Decide.svelte";
  import { getLive } from "#lib/api/live.svelte.ts";
  import {
    LISTS,
    listFrom,
    listOf,
    listWord,
    plainText,
    stateAt,
    stateView,
    whoText,
    type List,
  } from "#lib/approvals/model.ts";
  import { PROPOSAL_EVENTS, proposalsQuery } from "#lib/approvals/queries.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/approvals.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";

  /** Pages read without being asked while the chosen list is empty: the newest 500 proposals. */
  const PAGES_ALONE = 5;

  const ws = $derived(page.params.ws ?? "");
  const list = createInfiniteQuery(() => proposalsQuery(ws));
  $effect(() => getLive()?.watch(PROPOSAL_EVENTS));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 15_000);
    return () => clearInterval(timer);
  });

  const chosen = $derived(listFrom(shownUrl().searchParams));
  /** The list stays in the address, so a link, a reload or Back from a proposal opens the same one. */
  function choose(which: List) {
    const url = new URL(shownUrl().href);
    if (which === "waiting") url.searchParams.delete("list");
    else url.searchParams.set("list", which);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }
  // The dialog and its outcome, loaded beside the page. The buttons wait for it.
  const dialog = () => import("#lib/approvals/Decide.svelte");
  let decide = $state<Decide>();
  let busy = $state(false);
  const all = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const shown = $derived(all.filter((p) => listOf(p, now) === chosen));

  // A page of the answer can hold nothing this person may see, or nothing of the chosen list, and still not be the last.
  $effect(() => {
    const read = list.data?.pages.length ?? 0;
    if (shown.length === 0 && read > 0 && read < PAGES_ALONE && list.hasNextPage && !list.isFetching && !list.isError)
      void list.fetchNextPage();
  });
  const reading = $derived(
    list.isPending || (shown.length === 0 && list.isFetchingNextPage && (list.data?.pages.length ?? 0) < PAGES_ALONE),
  );

  const at = (iso: string): string => startedText(iso, now, locale());
  function emptyText(which: List): { title: string; body: string } {
    if (list.hasNextPage) return { title: m.noneReadTitle(), body: m.noneReadBody() };
    if (which === "waiting") return { title: m.emptyWaitingTitle(), body: m.emptyWaitingBody() };
    if (which === "decided") return { title: m.emptyDecidedTitle(), body: m.emptyDecidedBody() };
    return { title: m.emptyExpiredTitle(), body: m.emptyExpiredBody() };
  }
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <AreaHead {ws} entry="requests" current="approvals" title={m.title()} lead={m.intro()} help={m.rules()} />

  <div class="p-filters">
    <div class="p-chips" role="group" aria-label={m.filterLabel()}>
      {#each LISTS as which (which)}
        <button class="k-chip" type="button" aria-pressed={chosen === which} onclick={() => choose(which)}>
          {listWord(which)}
        </button>
      {/each}
    </div>
  </div>

  <div class="ap-outcome">
    <Lazy load={dialog}>
      {#snippet children(Dialog)}<Dialog bind:this={decide} bind:busy {ws} {now} />{/snippet}
    </Lazy>
  </div>

  {#if reading}
    <Loading lines={4} />
  {:else if list.isError && !list.isFetchNextPageError && all.length === 0}
    <ErrorState error={list.error} read onRetry={() => list.refetch()} />
  {:else}
    {#if shown.length === 0}
      {@const empty = emptyText(chosen)}
      <Empty title={empty.title} body={empty.body} icon="check" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={listWord(chosen)}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colChange()}</th>
              <th>{m.colAgent()}</th>
              <th>{m.colObject()}</th>
              {#if chosen !== "waiting"}<th>{m.colState()}</th>{/if}
              <th>{m.colFiled()}</th>
              <th>{m.colExpires()}</th>
              {#if chosen === "waiting"}<th><span class="sr-only">{m.colDecide()}</span></th>{/if}
            </tr>
          </thead>
          <tbody>
            {#each shown as p (p.id)}
              {@const view = stateView(stateAt(p, now))}
              <tr>
                <td class="lead ap-change" data-label={m.colChange()}>
                  <a class="mono" href={resolve("/(app)/w/[ws]/approvals/[proposal]", { ws, proposal: p.id })}>
                    {p.target}
                  </a>
                  <span class="ap-words">{m.agentSays({ summary: plainText(p.summary) })}</span>
                </td>
                <td class="ap-id" data-label={m.colAgent()}>{whoText(p.proposer)}</td>
                <td class="ap-id" data-label={m.colObject()}>
                  <span>{p.object_type} <span class="mono">{p.object_id}</span></span>
                </td>
                {#if chosen !== "waiting"}
                  <td data-label={m.colState()}><span class={badgeClass(view.tone)}>{view.word}</span></td>
                {/if}
                <td class="ap-time" data-label={m.colFiled()}>
                  <time datetime={p.created_at}>{at(p.created_at)}</time>
                </td>
                <td class="ap-time" data-label={m.colExpires()}>
                  <time datetime={p.expires_at}>{at(p.expires_at)}</time>
                </td>
                {#if chosen === "waiting"}
                  <td class="ap-decide">
                    <button
                      class="k-btn"
                      type="button"
                      disabled={busy || !decide}
                      aria-label={m.rejectOf({ target: p.target })}
                      onclick={() => decide?.ask("reject", p)}
                    >
                      {m.reject()}
                    </button>
                    <button
                      class="k-btn k-btn--primary"
                      type="button"
                      disabled={busy || !decide}
                      aria-label={m.acceptOf({ target: p.target })}
                      onclick={() => decide?.ask("accept", p)}
                    >
                      {m.accept()}
                    </button>
                  </td>
                {/if}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <More {list} label={m.more()} />
  {/if}
</div>
