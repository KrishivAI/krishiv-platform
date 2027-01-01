<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The compute picker of a page that runs statements (SQL, a notebook): the computes the person may USE, each with its state, size
     and (cloud) price an hour; the choice is kept per workspace (prefs.ts) and the SQL editor starts it on the first
     query. `compute.state` on the workspace stream refreshes the list (its key is under the workspace's computes).
     Absent while the person may use no compute. With exactly one there is nothing to choose: its name stands as a
     link to its page, with its state in words when it does not run (owner, 2026-12-30). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { chooseCompute, storedChoice } from "#lib/computes/current.svelte.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { price, stateView } from "#lib/computes/state.ts";
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import * as m from "#lib/i18n/gen/compute-state.ts";
  import Icon from "#lib/ui/Icon.svelte";

  // `compact`: the SQL editor's toolbar, where the state shows by its dot and the price sits beside the button.
  let { ws, compact = false }: { ws: string; compact?: boolean } = $props();

  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const list = $derived(usable.data?.items ?? []);
  // One choice a workspace for the whole tab (current.svelte.ts), so the frame's and the toolbar's picker agree.
  const current = $derived(pickCompute(list, storedChoice(ws), wsDefault.data));

  const dot = (tone: string) => (tone === "plain" ? "k-dot" : `k-dot k-dot--${tone}`);
  const meta = (c: { size: string; state: Parameters<typeof stateView>[0] }) =>
    m.pickerMeta({ size: c.size, state: stateView(c.state).word });
  const buttonMeta = (c: { size: string; state: Parameters<typeof stateView>[0] }) => (compact ? c.size : meta(c));

  function choose(name: string, close: () => void) {
    chooseCompute(ws, name);
    close();
  }
</script>

{#if current && list.length === 1}
  {@const view = stateView(current.state)}
  <a
    class="k-compute k-compute--one"
    href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: current.name })}
    aria-label={m.pickerOne({ name: current.name, meta: meta(current) })}
  >
    <span class={dot(view.tone)} aria-hidden="true"></span><span class="name">{current.name}</span>&#32;<span
      class="state"
    >
      {current.state === "running" ? "" : view.word}
    </span>
  </a>
{:else if current}
  <Dropdown label={m.pickerLabel({ name: current.name, meta: meta(current) })} buttonClass="k-compute">
    {#snippet button()}<span class={dot(stateView(current.state).tone)} aria-hidden="true"></span><span class="name">
        {current.name}
      </span>&#32;<span class="meta">
        {buttonMeta(current)}
      </span><Icon name="cd" small />{/snippet}
    {#snippet items(close)}
      <div class="lbl">{m.pickerHeading()}</div>
      {#each list as c (c.name)}
        {@const cost = price(sizes.data?.items.find((z) => z.name === c.size))}
        <button
          type="button"
          role="menuitemradio"
          aria-checked={c.name === current.name}
          onclick={() => choose(c.name, close)}
        >
          <span class={dot(stateView(c.state).tone)} aria-hidden="true"></span>{c.name}
          <span class="meta">{meta(c)}{cost ? `, ${m.pickerPrice({ price: cost })}` : ""}</span>
        </button>
      {/each}
      <hr />
      <a role="menuitem" href={resolve("/(app)/w/[ws]/computes", { ws })} onclick={close}>
        {m.pickerManage()}
      </a>
    {/snippet}
  </Dropdown>
{/if}
