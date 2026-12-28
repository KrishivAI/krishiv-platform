<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Shared with me and Shared by me: the workspace's shares in one direction, a row for an object and a person, with a
     kind filter kept in the address. The server reads them a page at a time and may stop early, which is said. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { endText } from "#lib/access/ends.ts";
  import { nameOf } from "#lib/access/name.ts";
  import { api, body } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import { kindResult } from "#lib/i18n/gen/kinds.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { shareKeys } from "./keys.ts";
  import { kindOf } from "./levels.ts";
  import { shares } from "./people.ts";
  import { resultList } from "./resultList.ts";
  import SharedHead from "./SharedHead.svelte";
  import { kindName, levelWord, pageOf, SHARED_KINDS } from "./words.ts";

  let { direction }: { direction: "with_me" | "by_me" } = $props();
  const ws = $derived(page.params.ws ?? "");
  const mine = $derived(direction === "by_me");
  /** The day a share was made: with the time as well, a phone row takes a third line. */
  const day = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const title = $derived(mine ? m.byMe() : m.withMe());
  // A shared result is no grant: it has its own list, shown with the grants of every kind or alone.
  const RESULT = "result";
  const kind = $derived([...SHARED_KINDS, RESULT].find((k) => k === page.url.searchParams.get("kind")) ?? "");
  const onlyResults = $derived(kind === RESULT);

  const resultTable = () => import("./ResultShares.svelte");
  const results = createInfiniteQuery(() => resultList(ws, direction, kind === "" || onlyResults));
  const resultRows = $derived(results.data?.pages.flatMap((p) => p.items) ?? []);

  const list = createInfiniteQuery(() => ({
    queryKey: shareKeys.shared(ws, direction, kind),
    enabled: !onlyResults,
    queryFn: async ({ pageParam }) =>
      body(
        await api.GET("/api/v1/w/{ws}/shared", {
          params: {
            path: { ws },
            query: { direction, ...(kind && { kind }), ...(pageParam && { page_token: pageParam }) },
          },
        }),
      ),
    initialPageParam: "",
    getNextPageParam: (last) => last.next_page_token,
  }));
  // A share that ends while the list is open leaves it within half a minute.
  let clock = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), 30_000);
    return () => clearInterval(timer);
  });
  const rows = $derived(
    shares(
      (list.data?.pages ?? []).flatMap((p) => p.items),
      Math.max(clock, list.dataUpdatedAt),
    ),
  );
  const truncated = $derived(list.data?.pages.at(-1)?.truncated === true);
  /** A row is one verb, so what is not loaded yet may raise a level that is shown. */
  const partial = $derived(truncated || list.hasNextPage);

  function choose(to: string) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(page.url.pathname + (to ? `?kind=${encodeURIComponent(to)}` : ""), { replace: true, reset: false });
  }
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>
<div class="k-page">
  <SharedHead {ws} open={direction} help={mine ? m.byMeHelp() : m.withMeHelp()} />
  <FilterRow label={m.filtersLabel()} set={kind ? 1 : 0}>
    <label class="k-filter">
      <span>{m.listKind()}</span>
      <select class="k-select" value={kind} onchange={(e) => choose(e.currentTarget.value)}>
        <option value="">{m.listAll()}</option>
        {#each SHARED_KINDS as k (k)}<option value={k}>{kindName(k)}</option>{/each}
        <option value={RESULT}>{kindResult()}</option>
      </select>
    </label>
  </FilterRow>
  {#if onlyResults}
    {#if results.isPending}
      <Loading lines={4} />
    {:else if results.isSuccess && resultRows.length === 0 && !results.hasNextPage}
      <Empty title={m.resultsNone()} body={mine ? m.resultsNoneByMe() : m.resultsNoneWithMe()} icon="users" />
    {/if}
  {:else if list.isPending || (rows.length === 0 && results.isLoading)}
    <Loading lines={4} />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else}
    {#if rows.length > 0}
      <!-- A long name makes the list scroll sideways on a small screen: the keyboard scrolls it too. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={title}>
        <table class="k-grid k-grid--rows">
          <thead>
            <tr>
              <th scope="col">{m.listName()}</th>
              <th scope="col">{m.listKind()}</th>
              <th scope="col">{mine ? m.listTo() : m.listFrom()}</th>
              <th scope="col">{m.level()}</th>
              <th scope="col">{m.listAt()}</th>
            </tr>
          </thead>
          <tbody>
            {#each rows as s (s.id)}
              {@const href = pageOf(ws, kindOf(s.object), s.name)}
              {@const access = s.level ? levelWord(s.level) : s.verbs.join(", ")}
              <tr>
                <td class="lead">
                  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- built by addressOf -->
                  {#if href}<a {href}>{s.name}</a>{:else}{s.name}{/if}
                </td>
                <td>{kindName(kindOf(s.object))}</td>
                <td class="wraps" data-label={mine ? m.listTo() : m.listFrom()}>
                  <span>
                    {nameOf(mine ? s.who : s.by)}
                    {#if !mine && s.who.kind !== "person"}
                      <span class="muted">{m.listThrough({ name: nameOf(s.who) })}</span>
                    {/if}
                  </span>
                </td>
                <td class="state wraps">
                  <span>
                    {#if partial && s.level !== "manage"}{m.levelSoFar({ level: access })}{:else}{access}{/if}
                    {#if s.creates.length > 0}{m.creates({ kinds: s.creates.map(kindName).join(", ") })}{/if}
                    {#if s.until}<span class="muted">{m.until({ when: endText(s.until) })}</span>{/if}
                  </span>
                </td>
                <td data-label={m.listAt()}><time datetime={s.at}>{day.format(new Date(s.at))}</time></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if list.hasNextPage || truncated}
      <Empty title={m.listNoneSoFar()} body={m.listNoneSoFarBody()} icon="users" />
    {:else if resultRows.length > 0 || results.hasNextPage}
      <!-- Only results are shared: their table, below, is the list. -->
    {:else if kind}
      <Empty title={m.listNoneOfKind()} body={m.listNoneOfKindBody()} icon="users" />
    {:else}
      <Empty
        title={mine ? m.byMeNone() : m.withMeNone()}
        body={mine ? m.byMeNoneBody() : m.withMeNoneBody()}
        icon="users"
      />
    {/if}
    {#if truncated}
      <div class="k-callout k-callout--plain" role="status">
        <Icon name="info" />
        <p>{m.listTruncated()}</p>
      </div>
    {/if}
    <More {list} label={m.listMore()} />
  {/if}
  {#if kind === "" || onlyResults}
    {#if results.isError && !results.isFetchNextPageError}
      <ErrorState read title={m.resultsFailed()} error={results.error} onRetry={() => results.refetch()} />
    {:else if resultRows.length > 0}
      <Lazy load={resultTable}>
        {#snippet children(ResultShares)}
          <ResultShares {ws} {mine} rows={resultRows} />
        {/snippet}
      </Lazy>
    {/if}
    <More list={results} label={m.resultsMore()} />
  {/if}
</div>

<style>
  /* A person's name and an access with its end date take a second line before the list has to scroll. */
  .wraps {
    white-space: normal;
  }
</style>
