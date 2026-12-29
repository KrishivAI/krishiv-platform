<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The palette (UI9): `Ctrl K` or `/`. It lists the commands and filters them as the person types. In a
     workspace it also lists the person's latest queries and, once something is typed, the catalog's names that hold it
     and what this tab has already read (`palette.ts`).
     Arrows move, Enter opens, Escape closes. -->
<script lang="ts">
  import { untrack } from "svelte";
  // Types only for the query client, and no router: every file this imports is named in the code each page loads.
  import type { QueryClient } from "@tanstack/svelte-query";
  import { commandsPlaceholder, signOut as signOutLabel } from "#lib/i18n/gen/frame.ts";
  import { startsFrom } from "#lib/i18n/gen/new.ts";
  import * as m from "#lib/i18n/gen/palette.ts";
  import Icon from "#lib/ui/Icon.svelte";

  import { loadPart } from "#lib/nav.ts";
  import { THEMES } from "#lib/theme.ts";
  import { setTheme, signOut, themeLabel } from "./account.ts";
  import type { Command, MenuEntry } from "./menu";
  import { newEntries, newLabel, newPath, originOf, takenBy } from "./new";
  import type { Entry, Found } from "./palette";
  import type { QueryRecord } from "#lib/queries/model.ts";

  let {
    menu,
    kinds,
    label,
    signOutFailed,
    base,
    ws,
    me,
    client,
    go,
    open = $bindable(false),
  }: {
    /** The menu's entries, each with its path under `base`, and the kinds that may be created. */
    menu: readonly MenuEntry[];
    kinds: readonly string[];
    label: (id: string) => string;
    /** Told the error when signing out failed. */
    signOutFailed: (error: Error | undefined) => void;
    base: string;
    /** The workspace, when the frame is one's. */
    ws?: string | undefined;
    /** The person's id, once known. */
    me?: string | undefined;
    client: QueryClient;
    /** Goes to a path that has the console's base. */
    go: (path: string) => void;
    open?: boolean;
  } = $props();

  const NEW: Record<string, () => string> = {
    query: m.paletteNewQuery,
    notebook: m.paletteNewNotebook,
    dashboard: m.paletteNewDashboard,
    file: m.paletteNewFile,
    catalog: m.paletteNewCatalog,
    connection: m.paletteNewConnection,
    job: m.paletteNewJob,
    pipeline: m.paletteNewPipeline,
    alert: m.paletteNewAlert,
    compute: m.paletteNewCompute,
  };
  // The page under the palette, as it is when the palette opens.
  const origin = $derived(open && ws !== undefined ? originOf(client, ws, new URL(location.href)) : {});

  // No word when it does not load: nothing on the page needs it.
  const showKeys = () =>
    void loadPart(() => import("./key-list.ts")).then(
      (k) => k.showKeyList(kinds.length > 0),
      () => {},
    );

  const commands = $derived<Command[]>([
    ...menu.map((e) => ({ id: `go:${e.id}`, label: m.paletteGo({ page: label(e.id) }), run: () => go(base + e.path) })),
    ...newEntries(kinds).map((e) => {
      const object = takenBy(e, origin);
      const path = newPath(e, origin);
      return {
        id: `new:${e.create}`,
        // "Load data" is an action already.
        label: NEW[e.create]?.() ?? newLabel(e.create),
        ...(object === undefined ? {} : { kind: startsFrom({ object }) }),
        run: () => go(base + path),
      };
    }),
    ...THEMES.map((t) => ({
      id: `theme:${t}`,
      label: m.paletteTheme({ theme: themeLabel(t) }),
      run: () => setTheme(client, t),
    })),
    { id: "keys", label: m.paletteKeys(), run: showKeys },
    { id: "sign-out", label: signOutLabel(), run: () => signOut(client, false, signOutFailed) },
  ]);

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
  let recent: QueryRecord[] = $state.raw([]);
  $effect(() => {
    if (!more || !open || ws === undefined || me === undefined) return;
    const stop = more.watchRecent(client, ws, me, (rows) => (recent = rows));
    return () => {
      stop();
      // One workspace's rows never become links of the next.
      recent = [];
    };
  });
  // The cache as it is when the palette opens.
  const objects = $derived(more && open && ws !== undefined ? more.loadedItems(client, ws) : []);

  let dialog: HTMLDialogElement | undefined = $state();
  let q = $state("");
  // The catalog's names, asked for once the typing rests, for a person who has the catalog.
  const typed = $derived(q.trim());
  const searches = $derived(menu.some((e) => e.id === "catalog"));
  let found: Found | undefined = $state.raw();
  $effect(() => {
    const loaded = more;
    if (!loaded || !open || ws === undefined || !searches || typed === "") {
      found = undefined;
      return;
    }
    const [space, text] = [ws, typed];
    // The rows of the text before stay, narrowed, until this one's are here.
    if (untrack(() => found) === undefined) found = { q: text, items: [], more: false, state: "asking" };
    let stop: (() => void) | undefined;
    const timer = setTimeout(() => {
      stop = loaded.watchFound(client, space, text, (now) => {
        if (now.state !== "asking") found = now;
      });
    }, loaded.REST_MS);
    return () => {
      clearTimeout(timer);
      stop?.();
    };
  });
  /** The entry an arrow or the mouse chose, kept when rows arrive above it (the recent queries come late). */
  let chosen: string | undefined = $state();
  const listId = $props.id();

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) {
      q = "";
      chosen = undefined;
      dialog.showModal();
    } else if (!open && dialog.open) dialog.close();
  });

  const from = $derived({
    commands,
    recent: more && ws !== undefined ? more.recentItems(ws, recent) : [],
    objects,
    found,
  });
  const note = $derived(more?.noteFor(q, from));
  const items = $derived.by((): Entry[] => {
    const loaded = more;
    if (loaded && ws !== undefined) return loaded.entriesFor(q, from, (path) => go(loaded.consolePath(path)));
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
    chosen = items[i]?.id;
  }

  const at = $derived(
    Math.max(
      0,
      items.findIndex((i) => i.id === chosen),
    ),
  );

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
      placeholder={more && ws !== undefined ? more.placeholder() : commandsPlaceholder()}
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
      {#if !note}<li class="grp" role="presentation">{m.paletteEmpty({ q: typed })}</li>{/if}
    {/each}
  </ul>
  <p class="note" role="status">{note ?? ""}</p>
  <footer><span>{m.paletteHint()}</span></footer>
</dialog>
