<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The datasets of a check and the tables they read from outside, one of them open: what it is, what changes, what it
     reads and what reads it. -->
<script lang="ts">
  import { tick } from "svelte";
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import { catalogPath, type Member } from "./graph.ts";
  import { changeText, kindText } from "./text.ts";

  let {
    ws,
    members,
    selected = $bindable(),
  }: {
    ws: string;
    members: readonly Member[];
    /** The name of the open one. */
    selected?: string | undefined;
  } = $props();

  const uid = $props.id();
  let list: HTMLElement | undefined = $state();
  const inside = $derived(members.filter((x) => x.dataset));
  const outside = $derived(members.filter((x) => !x.dataset));
  const titles = $derived(new Map(members.map((x) => [x.name, x.title])));

  /** Opens one and brings it into view; the focus goes to it if asked. */
  export async function reveal(name: string, focus: boolean): Promise<void> {
    selected = name;
    await tick();
    const row = list?.querySelector<HTMLElement>('button[aria-expanded="true"]');
    row?.scrollIntoView({ block: "nearest" });
    if (focus) row?.focus();
  }
</script>

{#snippet others(head: string, names: readonly string[])}
  {#if names.length > 0}
    <dt>{head}</dt>
    <dd>
      {#each names as name (name)}
        <button class="to" title={name} onclick={() => void reveal(name, true)}>{titles.get(name) ?? name}</button>
      {/each}
    </dd>
  {/if}
{/snippet}

{#snippet rows(some: readonly Member[])}
  <ul>
    {#each some as x, i (x.name)}
      {@const d = x.dataset}
      {@const open = x.name === selected}
      {@const at = `${uid}-${d ? "in" : "out"}-${String(i)}`}
      {@const path = catalogPath(x)}
      <li class:open>
        <button
          class="row"
          aria-expanded={open}
          aria-controls={open ? at : undefined}
          onclick={() => (selected = open ? undefined : x.name)}
        >
          <code>{x.name}</code>
          {#if d}<span>{kindText(d.kind)}{d.change === "unchanged" ? "" : ` · ${changeText(d.change)}`}</span>{/if}
        </button>
        {#if open}
          <div id={at} class="more">
            {#each [...(d?.reasons ?? []), ...(d?.warnings ?? [])] as line, n (n)}<p>{line}</p>{/each}
            {#if d?.user_code}<p>{m.deployUserCode()}</p>{/if}
            <dl>
              {@render others(m.reads(), x.reads)}
              {@render others(m.readBy(), x.readBy)}
            </dl>
            {#if path}<a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path })}>{m.openInCatalog()}</a>{/if}
          </div>
        {/if}
      </li>
    {/each}
  </ul>
{/snippet}

<div bind:this={list}>
  {@render rows(inside)}
  {#if outside.length > 0}
    <h3>{m.outsideTables()}</h3>
    {@render rows(outside)}
  {/if}
</div>

<style>
  ul {
    margin: var(--space-2) 0 0;
    padding: 0;
    list-style: none;
  }
  li {
    border-top: 1px solid var(--border);
    overflow-wrap: anywhere;
  }
  h3 {
    margin: var(--space-4) 0 0;
    font: var(--t-section);
  }
  .row {
    display: grid;
    width: 100%;
    min-height: 44px;
    align-content: center;
    padding: var(--space-2);
    border: 0;
    border-radius: var(--radius-md);
    background: none;
    color: var(--text);
    font: inherit;
    text-align: left;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .row:hover,
  .open .row {
    background: var(--surface-2);
  }
  .row span,
  dt {
    color: var(--muted);
  }
  .row:focus-visible,
  .to:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .more {
    padding: var(--space-2) var(--space-2) var(--space-3);
  }
  .more p {
    margin: 0 0 var(--space-2);
  }
  dl {
    margin: 0;
  }
  dd {
    margin: 0 0 var(--space-2);
  }
  .to {
    display: block;
    min-height: 32px;
    padding: var(--space-1) 0;
    border: 0;
    background: none;
    color: var(--text);
    font: inherit;
    text-align: left;
    text-decoration: underline;
    text-decoration-color: var(--btn-border);
    text-underline-offset: 3px;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .to:hover {
    text-decoration-color: var(--gold);
  }
</style>
