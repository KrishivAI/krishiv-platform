<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Tasks or datasets and what comes after what: a picture, and the same as a table. A narrow screen and a large graph open with the
     table; the picture is then drawn when asked for. -->
<script lang="ts">
  import { MediaQuery } from "svelte/reactivity";
  import { px } from "#lib/sql/cssom.ts";
  import * as m from "#lib/i18n/gen/flow.ts";
  import Icon from "../Icon.svelte";
  import { CARD, layout, type GraphEdge, type GraphNode } from "./graph.ts";
  import { markOf } from "./state.ts";
  import StateMark from "./StateMark.svelte";

  type Props = {
    nodes: readonly GraphNode[];
    edges: readonly GraphEdge[];
    /** What the graph shows, such as "Tasks of daily_orders". */
    label: string;
    /** The name of the table's first column, such as "Task". */
    nodeHead: string;
    /** The names of the columns with a node's neighbours, if they are not steps that run one after the other. */
    beforeHead?: string;
    afterHead?: string;
    selected?: string;
    /** Makes a node without `href` a button. */
    onselect?: (id: string) => void;
    /** Plain cards without the switch between picture and table, for a page that shows the same as a list. A large
     * graph keeps the switch. */
    quiet?: boolean;
  };
  let {
    nodes,
    edges,
    label,
    nodeHead,
    beforeHead = m.colAfter(),
    afterHead = m.colThen(),
    selected,
    onselect,
    quiet = false,
  }: Props = $props();

  /** Above this many nodes the table opens first. */
  const MANY = 200;
  /** Below this, three cards side by side do not fit beside the menu. */
  const narrow = new MediaQuery("(max-width: 819px)", false);
  let chosen = $state<"graph" | "table">();
  const view = $derived(chosen ?? (narrow.current || nodes.length > MANY ? "table" : "graph"));
  const drawn = $derived(layout(nodes, edges));
  const withState = $derived(nodes.some((n) => n.state));
  const titles = $derived(new Map(nodes.map((n) => [n.id, n.title])));

  type Side = { title: string; label?: string };
  /** Each node's neighbours, by name; one that is not in the graph is shown by its id. */
  const sides = $derived.by(() => {
    const out = new Map(nodes.map((n) => [n.id, { before: [] as Side[], after: [] as Side[] }]));
    for (const { from, to, label } of edges) {
      out.get(to)?.before.push({ title: titles.get(from) ?? from, label });
      out.get(from)?.after.push({ title: titles.get(to) ?? to, label });
    }
    return out;
  });
</script>

{#snippet name(node: GraphNode, inside: import("svelte").Snippet<[GraphNode]>, look: string)}
  {#if node.href}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page that uses this resolved it -->
    <a class={look} href={node.href} aria-current={node.id === selected ? "true" : undefined}>{@render inside(node)}</a>
  {:else if onselect}
    <button type="button" class={look} aria-pressed={node.id === selected} onclick={() => onselect(node.id)}>
      {@render inside(node)}
    </button>
  {:else}
    <span class={look}>{@render inside(node)}</span>
  {/if}
{/snippet}

{#snippet card(node: GraphNode)}
  {#if quiet && node.state}<StateMark state={node.state} />
  {:else if node.icon}<span class={["fl-icon", node.tone]}><Icon name={node.icon} /></span>{/if}
  <span class="fl-words">
    <span class="fl-top">
      {#if !quiet && node.state}<StateMark state={node.state} />{/if}
      <span class="fl-title" title={node.title}>{node.title}</span>
    </span>
    <!-- A line each: the two words together are wider than a card. -->
    {#if node.state}<span class="fl-under">{node.state.word}</span>{/if}
    {#if node.under}<span class="fl-under">{node.under}</span>{/if}
  </span>
{/snippet}

{#snippet plain(node: GraphNode)}{node.title}{/snippet}

{#snippet side(list: Side[])}
  {#each list as { title, label }, i (i)}
    <span class="fl-side">{title}{label ? ` (${label})` : ""}{i < list.length - 1 ? ", " : ""}</span>
  {:else}–{/each}
{/snippet}

<div class={["fl-graph", quiet && "fl-graph--quiet", view === "table" && "fl-graph--table"]}>
  {#if !quiet || nodes.length > MANY}
    <div class="k-seg fl-views" role="group" aria-label={m.viewLabel()}>
      <button type="button" aria-pressed={view === "graph"} onclick={() => (chosen = "graph")}>{m.viewGraph()}</button>
      <button type="button" aria-pressed={view === "table"} onclick={() => (chosen = "table")}>{m.viewTable()}</button>
    </div>
  {/if}

  {#if view === "graph"}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="fl-scroll" role="region" aria-label={label} tabindex="0">
      <div class="fl-plane" {@attach px("width", drawn.width)} {@attach px("height", drawn.height)}>
        <svg width={drawn.width} height={drawn.height} aria-hidden="true" focusable="false">
          {#each drawn.lines as line (JSON.stringify([line.from, line.to]))}
            <g class={["fl-line", line.back && "fl-line--back"]}>
              <path d={line.path} />
              <path class="fl-head" d={line.head} />
            </g>
          {/each}
        </svg>
        <ul>
          {#each drawn.cards as { node, x, y } (node.id)}
            <li
              {@attach px("left", x)}
              {@attach px("top", y)}
              {@attach px("width", CARD.width)}
              {@attach px("height", CARD.height)}
            >
              {@render name(node, card, `fl-card fl-card--${node.state ? markOf(node.state) : "bare"}`)}
            </li>
          {/each}
        </ul>
      </div>
    </div>
  {/if}

  <table class="k-grid fl-table" aria-label={label}>
    <thead>
      <tr>
        <th scope="col">{nodeHead}</th>
        {#if withState}<th scope="col">{m.colState()}</th>{/if}
        <th scope="col">{beforeHead}</th>
        <th scope="col">{afterHead}</th>
      </tr>
    </thead>
    <tbody>
      {#each nodes as node (node.id)}
        <tr>
          <th scope="row">
            {@render name(node, plain, "fl-name")}
            {#if node.under}<span class="fl-note">{node.under}</span>{/if}
          </th>
          {#if withState}
            <td>
              {#if node.state}<span class="fl-state"><StateMark state={node.state} />{node.state.word}</span>{/if}
            </td>
          {/if}
          <td data-label={beforeHead}>{@render side(sides.get(node.id)?.before ?? [])}</td>
          <td class="fl-then">{@render side(sides.get(node.id)?.after ?? [])}</td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  .fl-graph {
    min-width: 0;
  }
  .fl-views {
    margin-bottom: var(--space-3);
  }
  .fl-scroll {
    overflow: auto;
    padding: 4px;
  }
  .fl-plane {
    position: relative;
  }
  .fl-plane svg {
    position: absolute;
    inset: 0;
  }
  .fl-plane ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .fl-plane li {
    position: absolute;
  }
  .fl-line path {
    fill: none;
    stroke: var(--border-strong);
    stroke-width: 1.5;
  }
  .fl-line--back path:not(.fl-head) {
    stroke-dasharray: 5 4;
  }
  .fl-card {
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: var(--space-2);
    width: 100%;
    height: 100%;
    padding: 0 var(--space-3);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text);
    font: inherit;
    text-align: start;
    text-decoration: none;
  }
  a.fl-card,
  button.fl-card {
    cursor: pointer;
  }
  a.fl-card:hover,
  button.fl-card:hover {
    background: var(--row-hover);
  }
  .fl-card--err,
  a.fl-card--err:hover,
  button.fl-card--err:hover {
    border-color: var(--err);
    background: var(--err-bg);
  }
  /* A page that only shows its steps: the mark alone says how each went. */
  .fl-graph--quiet .fl-card {
    gap: var(--space-3);
    border: 1px solid var(--border);
    background: var(--bg);
  }
  .fl-graph--quiet :is(a, button).fl-card:hover {
    background: var(--row-hover);
  }
  .fl-graph--quiet button.fl-card[aria-pressed="true"]:not(:focus-visible) {
    outline: 0;
    border-color: var(--gold);
  }
  .fl-icon {
    display: grid;
    flex: none;
    color: var(--muted);
  }
  .fl-icon.err {
    color: var(--err);
  }
  .fl-card--none,
  .fl-card--wait {
    border-style: dashed;
  }
  .fl-card[aria-current="true"],
  .fl-card[aria-pressed="true"] {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .fl-card:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: 2px;
  }
  .fl-words {
    display: grid;
    width: 100%;
    min-width: 0;
  }
  .fl-top {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .fl-title {
    overflow: hidden;
    font-weight: 600;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  /* A card has room for the title and two of these lines. */
  .fl-under {
    color: var(--text-2);
    font-size: 13px;
    line-height: 16px;
  }
  .fl-table {
    display: none;
  }
  .fl-table th[scope="row"] {
    text-align: start;
    font-weight: 600;
  }
  .fl-table td,
  .fl-table th[scope="row"] {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .fl-state {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    white-space: nowrap;
  }
  .fl-name {
    font-weight: 600;
  }
  .fl-note {
    display: block;
    color: var(--text-2);
    font-size: 13px;
    font-weight: 400;
  }
  button.fl-name {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font-family: inherit;
    font-size: inherit;
    text-align: start;
    cursor: pointer;
  }
  .fl-graph--table .fl-table {
    display: table;
  }
  @media (max-width: 767px) {
    .fl-table thead,
    .fl-then {
      display: none;
    }
    .fl-graph--table .fl-table,
    .fl-table tbody {
      display: block;
    }
    .fl-table tr {
      display: grid;
      grid-template-columns: 1fr auto;
      align-items: center;
      column-gap: var(--space-3);
      padding: 4px 0 8px;
      border-bottom: 1px solid var(--border);
    }
    .fl-table th[scope="row"],
    .fl-table td {
      height: auto;
      padding: 0;
      border: 0;
    }
    .fl-table td[data-label] {
      grid-column: 1 / -1;
      color: var(--text-2);
      font-size: 13px;
    }
    .fl-table td[data-label]::before {
      content: attr(data-label) ": ";
    }
    /* A full touch target. */
    .fl-views button {
      height: auto;
      min-height: 44px;
    }
  }
</style>
