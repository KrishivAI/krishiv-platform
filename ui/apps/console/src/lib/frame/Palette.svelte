<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The palette (UI9): `Ctrl K` or `/`. It lists the commands and filters them as the person types. In a
     workspace it also lists the person's latest queries and, once something is typed, the objects this tab has already
     read (`palette.ts`): the server has no search over a workspace, so none is asked for.
     Arrows move, Enter opens, Escape closes. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { createQuery, skipToken, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath, openPath } from "#lib/nav.ts";
  import Icon from "#lib/ui/Icon.svelte";

  import type { Command } from "./menu";
  import type { Entry } from "./palette";

  let {
    commands,
    ws,
    me,
    open = $bindable(false),
  }: {
    commands: Command[];
    /** The workspace, when the frame is one's. */
    ws?: string | undefined;
    /** The person's id, once known. */
    me?: string | undefined;
    open?: boolean;
  } = $props();

  const client = useQueryClient();
  // Loaded by itself, so its files are not named in the code every page loads. Until it is here, or when it does not
  // load, the palette has its commands.
  let more: typeof import("./palette") | undefined = $state.raw();
  $effect(() => {
    if (ws !== undefined && open && !more)
      import("./palette").then(
        (loaded) => (more = loaded),
        () => undefined,
      );
  });
  // Read when the palette opens. A failed read leaves the group out: the Queries page is one entry below.
  const recent = createQuery(() =>
    more && ws !== undefined && me !== undefined
      ? { ...more.recentQuery(ws, me), enabled: open }
      : { queryKey: ["w", ws ?? "", "query", "palette", me ?? ""] as const, queryFn: skipToken },
  );
  // The cache as it is when the palette opens.
  const objects = $derived(more && open && ws !== undefined ? more.loadedItems(client, ws) : []);

  let dialog: HTMLDialogElement | undefined = $state();
  let q = $state("");
  let at = $state(0);
  /** The entry an arrow or the mouse chose, kept when rows arrive above it (the recent queries come late). */
  let chosen: string | undefined = $state();
  const listId = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      q = "";
      at = 0;
      chosen = undefined;
      dialog.showModal();
    } else if (!open && dialog.open) dialog.close();
  });

  const items = $derived.by((): Entry[] => {
    if (more && ws !== undefined)
      return more.entriesFor(
        q,
        { commands, recent: more.recentItems(ws, recent.data ?? []), objects },
        (path) => void openPath(consolePath(path), goto),
      );
    const needle = q.trim().toLowerCase();
    return commands
      .filter((c) => c.label.toLowerCase().includes(needle))
      .map((c) => ({ ...c, group: "commands" as const }));
  });
  function run(c: Command | undefined) {
    if (!c) return;
    open = false;
    c.run();
  }

  function choose(i: number) {
    at = i;
    chosen = items[i]?.id;
  }

  $effect(() => {
    at = Math.max(
      0,
      items.findIndex((i) => i.id === chosen),
    );
  });

  function step(by: 1 | -1) {
    choose(items.length ? (at + by + items.length) % items.length : 0);
    // With objects the list is longer than its box.
    document.getElementById(`${listId}-${at}`)?.scrollIntoView({ block: "nearest" });
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      step(1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      step(-1);
    } else if (e.key === "Enter") {
      e.preventDefault();
      run(items[at]);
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
      placeholder={more && ws !== undefined ? more.placeholder() : m.commandsPlaceholder()}
      onkeydown={onKey}
    />
  </div>
  <ul id={listId} role="listbox" aria-label={m.paletteLabel()}>
    {#each items as item, i (item.id)}
      {#if item.group !== items[i - 1]?.group}
        <li class="grp" role="presentation">{more ? more.groupLabel[item.group]() : m.paletteCommands()}</li>
      {/if}
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <li
        id={`${listId}-${i}`}
        class={["it", i === at && "on"]}
        role="option"
        aria-selected={i === at}
        onclick={() => run(item)}
        onmousemove={() => choose(i)}
      >
        {#if item.kind}
          <span class="name">{item.label}</span><span class="ctx">{item.kind}</span>
        {:else}
          {item.label}
        {/if}
      </li>
    {:else}
      <li class="grp" role="presentation">{m.paletteEmpty({ q: q.trim() })}</li>
    {/each}
  </ul>
  <footer><span>{m.paletteHint()}</span></footer>
</dialog>
