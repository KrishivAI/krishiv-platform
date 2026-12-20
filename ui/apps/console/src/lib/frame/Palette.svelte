<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The palette (UI9): `Ctrl K` or `/`. Empty, it lists the person's recent objects and the
     commands; typed, it searches the workspace (debounced 150 ms) and filters the commands. Only what the person may
     see: the server answers from their grants (Q4). Arrows move, Enter opens, Escape closes. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath, openPath, ownPath } from "#lib/nav.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import Icon from "#lib/ui/Icon.svelte";

  import type { Command } from "./menu";

  type Item = { key: string; group: "recent" | "results" | "commands"; label: string; ctx?: string; run: () => void };

  // Without a workspace (organization and `/me` pages) there is nothing to search: commands only.
  let {
    ws,
    commands,
    open = $bindable(false),
  }: { ws: string | undefined; commands: Command[]; open?: boolean } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  let q = $state("");
  let debounced = $state("");
  let at = $state(0);
  const listId = $props.id();

  $effect(() => {
    const value = q.trim();
    const timer = setTimeout(() => (debounced = value), 150);
    return () => clearTimeout(timer);
  });

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      q = "";
      debounced = "";
      at = 0;
      dialog.showModal();
    } else if (!open && dialog.open) dialog.close();
  });

  const recent = createQuery(() => ({
    queryKey: keys.recent(),
    queryFn: async () => body(await api.GET("/api/v1/me/recent")),
    enabled: open && debounced === "",
  }));
  const search = createQuery(() => ({
    queryKey: keys.search(ws ?? "", debounced),
    queryFn: async () =>
      body(await api.GET("/api/v1/w/{ws}/search", { params: { path: { ws: ws ?? "" }, query: { q: debounced } } })),
    enabled: open && debounced !== "" && ws !== undefined,
  }));

  function openObject(path: string | undefined) {
    if (!path) return;
    open = false;
    // A path from the server is a console path; anything else is ignored rather than followed.
    const own = ownPath(path, location.origin);
    if (own !== undefined) void openPath(consolePath(own), goto);
  }

  const items = $derived.by((): Item[] => {
    const needle = debounced.toLowerCase();
    const objects = (debounced === "" ? recent.data?.items : search.data?.items) ?? [];
    const group = debounced === "" ? "recent" : "results";
    const found: Item[] = objects.map((o) => ({
      key: `${o.type}:${o.id}`,
      group,
      label: o.name,
      ctx: o.context ?? o.type,
      run: () => openObject(o.path),
    }));
    const cmds: Item[] = commands
      .filter((c) => needle === "" || c.label.toLowerCase().includes(needle))
      .map((c) => ({
        key: `cmd:${c.id}`,
        group: "commands",
        label: c.label,
        run: () => {
          open = false;
          c.run();
        },
      }));
    return [...found, ...cmds];
  });

  $effect(() => {
    if (at >= items.length) at = Math.max(0, items.length - 1);
  });

  function onKey(e: KeyboardEvent) {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      at = items.length ? (at + 1) % items.length : 0;
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      at = items.length ? (at - 1 + items.length) % items.length : 0;
    } else if (e.key === "Enter") {
      e.preventDefault();
      items[at]?.run();
    }
  }

  function groupLabel(g: Item["group"]): string {
    switch (g) {
      case "recent":
        return m.paletteRecent();
      case "results":
        return m.paletteResults();
      default:
        return m.paletteCommands();
    }
  }
</script>

<dialog
  bind:this={dialog}
  class="k-palette"
  aria-label={m.paletteLabel()}
  oncancel={() => (open = false)}
  onclose={() => {
    // A `close` that arrives after a quick reopen is stale (it is queued after Escape's `cancel`).
    if (!dialog?.open) open = false;
  }}
  onclick={(e) => {
    if (e.target === dialog) open = false;
  }}
>
  <div class="q">
    <Icon name="search" />
    <!-- svelte-ignore a11y_autofocus -->
    <input
      bind:value={q}
      autofocus
      role="combobox"
      aria-expanded="true"
      aria-controls={listId}
      aria-activedescendant={items[at] ? `${listId}-${at}` : undefined}
      aria-label={m.paletteLabel()}
      placeholder={m.searchPlaceholder()}
      onkeydown={onKey}
    />
  </div>
  <ul id={listId} role="listbox" aria-label={m.paletteLabel()}>
    {#each items as item, i (item.key)}
      {#if i === 0 || items[i - 1]?.group !== item.group}
        <li class="grp" role="presentation">{groupLabel(item.group)}</li>
      {/if}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <li
        id={`${listId}-${i}`}
        class={["it", i === at && "on"]}
        role="option"
        aria-selected={i === at}
        onclick={() => item.run()}
        onmousemove={() => (at = i)}
      >
        {item.label}{#if item.ctx}<span class="ctx">{item.ctx}</span>{/if}
      </li>
    {:else}
      <li class="grp" role="presentation">
        {debounced === "" ? m.paletteNoRecent() : m.paletteEmpty({ q: debounced })}
      </li>
    {/each}
  </ul>
  <footer><span>{m.paletteHint()}</span></footer>
</dialog>
