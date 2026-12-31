<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Lineage tab: what an object is made from and what uses it, as two lists of its direct neighbours. The whole
     picture is one step on: three steps each way and a step more on request, with a table under it that says the same
     in words and is all there is on a phone. An empty answer says what is recorded and what is not, never that nothing
     depends on it. -->
<script lang="ts">
  import { tick } from "svelte";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { ObjectItem } from "#lib/catalog/objects.ts";
  import { USED_BY_SERVED } from "#lib/catalog/served.ts";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { px } from "#lib/sql/cssom.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import ImpactNotice from "./ImpactNotice.svelte";
  import { CARD, type Card, edgeKey, merge, place } from "./layout.ts";
  import {
    type Change,
    coverageOf,
    graphQuery,
    type LineageGraph,
    type LineageNode,
    nameOf,
    nodeKey,
    pageOf,
    neighboursOf,
    titleOf,
  } from "./lineage.ts";
  import UsedBy from "./UsedBy.svelte";
  import { branchText, kindText, labelOf, nearText, shortName, sourceText } from "./words.ts";

  let {
    ws,
    object,
    columns,
  }: { ws: string; object: Pick<ObjectItem, "id" | "kind" | "full_name">; columns: readonly string[] } = $props();

  const client = useQueryClient();
  const uid = $props.id();
  const id = $derived(nodeKey(object));
  let copies = $state(false);
  // The answer without copies stays in view while the one with them is read, and the other way round.
  const first = createQuery(() => ({
    ...graphQuery(ws, id, copies),
    retry: false,
    placeholderData: (before: LineageGraph | undefined) => (before?.focus === id ? before : undefined),
  }));

  // The steps opened after the first answer, by the node they start from. They belong to the answer they were opened on:
  // once that is read again, an older step could bring back what is gone.
  type Steps = ReadonlyMap<string, LineageGraph>;
  const NONE: Steps = new Map();
  const answer = $derived(JSON.stringify([id, copies, first.dataUpdatedAt]));
  let opened = $state.raw({ on: "", steps: NONE });
  const steps = $derived(opened.on === answer ? opened.steps : NONE);
  let opening = $state<string>();
  let openFailed = $state.raw<{ on: string; error: unknown; card: Card }>();
  // A failure belongs to the answer it was asked on, as an opened step does.
  const failedOpen = $derived(openFailed?.on === answer ? openFailed : undefined);
  let selfEdges = $state(false);
  // Kept here: a read that fails takes the picture away, and it comes back as it was left.
  let wholeOpen = $state(false);
  let picked = $state<string>();

  const whole = $derived(first.data && merge(first.data, [...steps.values()]));
  const placed = $derived(whole && place(whole, new Set(steps.keys())));
  const sources = $derived(first.data ? neighboursOf(first.data, "up") : []);
  const targets = $derived(first.data ? neighboursOf(first.data, "down") : []);
  const byId = $derived(new Map((whole?.nodes ?? []).map((n) => [n.id, n])));
  const hasSelf = $derived(whole?.edges.some((e) => e.from === e.to) ?? false);
  const edges = $derived((whole?.edges ?? []).filter((e) => selfEdges || e.from !== e.to));
  // A picked card that a toggle took away no longer narrows the table.
  const only = $derived(picked !== undefined && byId.has(picked) ? picked : undefined);
  const rows = $derived(only === undefined ? edges : edges.filter((e) => e.from === only || e.to === only));

  const list = $derived(new Intl.ListFormat(locale()));
  const day = $derived(new Intl.DateTimeFormat(locale(), { dateStyle: "medium", timeZone: timeZone() }));
  const dayText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? day.format(t) : iso;
  };
  const coverage = $derived(coverageOf(first.data?.coverage ?? []));

  let what = $state<"" | Change["change"]>("");
  let column = $state("");
  const change = $derived<Change | undefined>(
    what === ""
      ? undefined
      : what === "drop_column"
        ? column === ""
          ? undefined
          : { change: what, column }
        : { change: what },
  );

  const nameAt = (node: string) => {
    const n = byId.get(node);
    return n ? nameOf(n) : node;
  };

  const onlyLabel = $derived.by(() => {
    const n = only === undefined ? undefined : byId.get(only);
    return n ? labelOf(n) : "";
  });

  async function more(card: Card) {
    if (!card.more || opening !== undefined || first.isPlaceholderData) return;
    opening = card.node.id;
    openFailed = undefined;
    const on = answer;
    try {
      const next = await client.fetchQuery({ ...graphQuery(ws, card.node.id, copies, card.more, 1), retry: false });
      if (on === answer) opened = { on, steps: new Map([...steps, [card.node.id, next]]) };
    } catch (error) {
      openFailed = { on, error, card };
    } finally {
      opening = undefined;
    }
    await tick();
    // The button is gone: the focus goes to its card, or on a phone to the table, unless it was moved meanwhile.
    if (failedOpen || document.activeElement !== document.body) return;
    const at = document.getElementById(`${uid}-${card.node.id}`);
    (at?.offsetParent ? at : document.getElementById(`${uid}-rows`))?.focus();
  }
</script>

{#snippet marks(n: LineageNode)}
  {#if n.dropped}<span class="k-badge k-badge--warn">{m.dropped()}</span>{/if}
  {#if n.branch_id}<span class="k-badge" title={n.branch_id}>{branchText(n.branch_id)}</span>{/if}
{/snippet}

{#snippet end(node: string)}
  {@const n = byId.get(node)}
  {@const href = n && node !== id ? pageOf(ws, n) : undefined}
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- pageOf resolves it -->
  {#if href}<a {href}>{nameAt(node)}</a>{:else}{nameAt(node)}{/if}
  {#if n}{@render marks(n)}{/if}
{/snippet}

{#snippet copiesBox()}
  <label class="k-check"><input type="checkbox" bind:checked={copies} /> {m.showCopies()}</label>
{/snippet}

{#if first.isPending}
  <Loading />
{:else if first.isError}
  <!-- The way back to the answer without copies. -->
  {#if copies}{@render copiesBox()}{/if}
  <ErrorState read error={first.error} onRetry={() => first.refetch()} />
{:else if placed}
  <div class="l-view">
    <div class="l-lists">
      <section aria-labelledby="{uid}-from">
        <h2 id="{uid}-from">{m.comesFrom()}</h2>
        {#if sources.length === 0}
          <p class="l-note">{m.comesFromNone()}</p>
        {:else}
          <ul class="k-list">
            {#each sources as near (near.node.id)}
              <ListRow
                name={shortName(near.node, object.full_name)}
                href={pageOf(ws, near.node)}
                line={nearText(near)}
              />
            {/each}
          </ul>
        {/if}
      </section>

      {#if USED_BY_SERVED}<UsedBy {ws} node={id} {dayText} {targets} of={object.full_name} />{/if}
    </div>

    <p class="l-note l-covered">
      {#if coverage.recorded.length === 0}
        {m.coverageNone()}
      {:else}
        {m.recorded({
          sources: list.format(
            coverage.recorded.map((c) => m.recordedSince({ source: sourceText(c.source), date: dayText(c.since) })),
          ),
        })}
        {#if coverage.missing.length > 0}
          {m.notRecorded({ sources: list.format(coverage.missing.map(sourceText)) })}
        {/if}
      {/if}
    </p>

    <details bind:open={wholeOpen}>
      <summary>
        <h2>{m.wholePicture()}</h2>
        <Icon name="cd" small />
      </summary>
      <div class="l-whole">
        <!-- The answer does not say whether it left out copies, so they can always be asked for. -->
        <div class="l-toggles" aria-busy={first.isPlaceholderData}>
          {#if hasSelf}
            <label class="k-check"><input type="checkbox" bind:checked={selfEdges} /> {m.showSelf()}</label>
          {/if}
          {@render copiesBox()}
        </div>
        {#if whole?.edges.length === 0}
          <Empty title={m.none()} body={m.noneBody()} icon="db" />
        {:else}
          {#if whole?.truncated}<p class="l-note" role="status">{m.truncated()}</p>{/if}
          <!-- A wide picture scrolls with the arrow keys. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="l-scroll" role="group" aria-label={m.graphLabel({ name: object.full_name })} tabindex="0">
            <div class="l-plane" {@attach px("width", placed.width)} {@attach px("height", placed.height)}>
              <svg width={placed.width} height={placed.height} aria-hidden="true">
                {#each placed.lines as line (line.key)}
                  <path
                    d={line.d}
                    class={{ hidden: line.edge.through_hidden, lit: line.edge.from === only || line.edge.to === only }}
                  >
                    {#if line.edge.through_hidden}<title>{m.throughHidden()}</title>{/if}
                  </path>
                {/each}
              </svg>
              {#each placed.cards as card (card.node.id)}
                {@const n = card.node}
                {@const t = titleOf(n)}
                {@const href = n.id === id ? undefined : pageOf(ws, n)}
                <div
                  class={["l-card", card.rank === 0 && n.id === id && "focus", n.id === only && "picked"]}
                  {@attach px("left", card.x)}
                  {@attach px("top", card.y)}
                  {@attach px("width", CARD.width)}
                  {@attach px("height", CARD.height)}
                >
                  <span class="l-title" title={nameOf(n)}>
                    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- pageOf resolves it -->
                    {#if href}<a {href}>{t.title}</a>{:else}{t.title}{/if}
                    {#if selfEdges && placed.loops.has(n.id)}
                      <span class="l-loop" role="img" aria-label={m.self()} title={m.self()}>↻</span>
                    {/if}
                  </span>
                  <span class="l-under">
                    <span class="l-kind">
                      {n.id === id ? m.thisObject() : kindText(n.kind)}{t.within && ` · ${t.within}`}
                    </span>
                    {@render marks(n)}
                  </span>
                  <button
                    id="{uid}-{n.id}"
                    class="l-pick"
                    type="button"
                    aria-pressed={n.id === only}
                    aria-label={m.connectionsOf({ name: labelOf(n) })}
                    title={m.connectionsOf({ name: labelOf(n) })}
                    onclick={() => (picked = n.id === only ? undefined : n.id)}
                  >
                    ⋯
                  </button>
                  {#if card.more}
                    <button
                      class={["l-more", card.more === "both" ? (card.rank > 0 ? "down" : "up") : card.more]}
                      type="button"
                      disabled={opening !== undefined}
                      aria-label={m.moreOf({ name: labelOf(n) })}
                      title={m.more()}
                      onclick={() => more(card)}
                    >
                      +
                    </button>
                  {/if}
                </div>
              {/each}
            </div>
          </div>
          {#if failedOpen}
            {@const again = failedOpen.card}
            <div tabindex="-1" {@attach (node: HTMLElement) => node.focus()}>
              <ErrorState read error={failedOpen.error} onRetry={() => more(again)} />
            </div>
          {/if}

          <section aria-labelledby="{uid}-rows">
            <div class="l-rows-head">
              <h2 id="{uid}-rows" tabindex="-1">
                {only === undefined ? m.connections() : m.connectionsOf({ name: onlyLabel })}
              </h2>
              {#if only !== undefined}
                <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={() => (picked = undefined)}>
                  {m.showAll()}
                </button>
              {/if}
            </div>
            <div class="k-grid-wrap">
              <table class="k-grid k-grid--cards l-rows">
                <thead>
                  <tr><th>{m.from()}</th><th>{m.to()}</th></tr>
                </thead>
                <tbody>
                  {#each rows as e (edgeKey(e))}
                    <tr>
                      <td class="lead long">{@render end(e.from)}</td>
                      <td class="long" data-label={m.to()}>
                        <span>
                          {@render end(e.to)}
                          {#if e.through_hidden}<span class="k-badge">{m.throughHidden()}</span>{/if}
                        </span>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            <div class="l-steps">
              {#each placed.cards.filter((c) => c.more) as card (card.node.id)}
                <button
                  class="k-btn k-btn--sm"
                  type="button"
                  disabled={opening !== undefined}
                  onclick={() => more(card)}
                >
                  {m.moreOf({ name: labelOf(card.node) })}
                </button>
              {/each}
            </div>
          </section>
        {/if}
      </div>
    </details>

    <details>
      <summary>
        <h2>{m.check()}</h2>
        <Icon name="cd" small />
      </summary>
      <div class="l-check">
        <p class="l-note">{m.checkIntro()}</p>
        <div class="l-fields">
          <div class="k-field">
            <label for="{uid}-what">{m.change()}</label>
            <span class="k-select-wrap">
              <select id="{uid}-what" class="k-select" bind:value={what}>
                <option value="">{m.choose()}</option>
                <option value="drop">{m.changeDrop()}</option>
                <option value="rename">{m.changeRename()}</option>
                {#if columns.length > 0}<option value="drop_column">{m.changeColumn()}</option>{/if}
              </select><Icon name="cd" small />
            </span>
          </div>
          {#if what === "drop_column"}
            <div class="k-field">
              <label for="{uid}-column">{m.column()}</label>
              <span class="k-select-wrap">
                <select id="{uid}-column" class="k-select" bind:value={column}>
                  <option value="">{m.choose()}</option>
                  {#each columns as c (c)}<option value={c}>{c}</option>{/each}
                </select><Icon name="cd" small />
              </span>
            </div>
          {/if}
        </div>
        {#if what === "drop_column"}<p class="l-note">{m.columnNote()}</p>{/if}
        {#if change}<ImpactNotice {ws} node={id} of={change} />{/if}
      </div>
    </details>
  </div>
{/if}

<style>
  .l-view,
  .l-whole,
  .l-check {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .l-view,
  .l-whole {
    gap: var(--space-4);
  }
  /* Side by side where both have room for a name and its line. */
  .l-lists {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 420px), 1fr));
    align-items: start;
    gap: var(--space-6) var(--space-8);
  }
  /* A row measures its own column: beside each other, neither is wide enough for the line to stand beside the name. */
  .l-lists > :global(section) {
    container-type: inline-size;
  }
  .l-lists > section {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .l-view h2 {
    margin: 0;
    font: var(--t-section);
  }
  summary {
    display: flex;
    align-items: center;
    justify-content: space-between;
    min-height: 56px;
    border-bottom: 1px solid var(--border);
    list-style: none;
    cursor: pointer;
  }
  summary::-webkit-details-marker {
    display: none;
  }
  details > div {
    padding-top: var(--space-4);
  }
  details[open] > summary > :global(svg) {
    transform: rotate(180deg);
  }
  .l-note {
    margin: 0;
    color: var(--text-2);
  }
  .l-covered {
    color: var(--muted);
  }
  .l-toggles,
  .l-fields,
  .l-rows-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-4);
  }
  .l-rows-head {
    margin-bottom: var(--space-2);
  }
  .l-scroll {
    overflow: auto;
    max-height: 70vh;
    padding: var(--space-4);
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
  }
  .l-scroll:focus-visible {
    outline: 2px solid var(--focus);
  }
  .l-plane {
    position: relative;
    margin: 0 auto;
  }
  .l-plane svg {
    position: absolute;
    inset: 0;
  }
  path {
    fill: none;
    stroke: var(--muted);
    stroke-width: 1.5;
  }
  path.hidden {
    stroke-dasharray: 5 5;
  }
  path.lit {
    stroke: var(--accent);
    stroke-width: 2.5;
  }
  .l-card {
    position: absolute;
    display: grid;
    align-content: center;
    gap: 2px;
    box-sizing: border-box;
    padding: 0 36px 0 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
  }
  .l-card.focus {
    border-color: var(--accent);
    background: var(--surface-2);
  }
  .l-card.picked {
    box-shadow: 0 0 0 2px var(--focus);
  }
  .l-title,
  .l-kind {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .l-under {
    display: flex;
    flex-wrap: wrap;
    gap: 2px var(--space-1);
    min-width: 0;
    font-size: 12px;
    color: var(--muted);
  }
  .l-pick,
  .l-more {
    position: absolute;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 1px solid transparent;
    border-radius: var(--radius-pill);
    background: none;
    color: var(--text-2);
    line-height: 1;
    cursor: pointer;
  }
  .l-pick {
    top: 3px;
    right: 6px;
  }
  .l-pick:hover,
  .l-more {
    border-color: var(--border);
    background: var(--surface-2);
  }
  .l-more {
    top: 29px;
  }
  .l-more.down {
    right: -13px;
  }
  .l-more.up {
    left: -13px;
  }
  /* Whole names, on more lines where the page is narrow: the table never scrolls sideways. */
  @media (min-width: 768px) {
    .l-rows th,
    .l-rows td {
      padding-block: 6px;
      white-space: normal;
    }
  }
  .l-rows .long {
    overflow-wrap: anywhere;
  }
  /* The column's name beside the value on a phone stays whole. */
  .l-rows .long::before {
    flex: none;
    overflow-wrap: normal;
  }
  .l-steps {
    display: none;
  }
  /* A phone has no room for a picture of columns: the table holds the same, and the steps on from it stand under it. */
  @media (max-width: 767px) {
    .l-scroll,
    .l-rows td:empty {
      display: none;
    }
    .l-steps {
      display: grid;
      gap: var(--space-2);
      margin-top: var(--space-3);
    }
    .l-steps .k-btn {
      height: auto;
      min-height: 44px;
      white-space: normal;
      overflow-wrap: anywhere;
    }
    .l-toggles .k-check {
      min-height: 44px;
    }
  }
</style>
