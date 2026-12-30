<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of every signed-in page (UI6): top bar with
     search, + New and the user menu (own pages, Admin, Docs, theme, sign out); the menu, an icon rail under 1280 px and a drawer under 768 px, with the
     workspace at its top where there are several (`several.svelte.ts`): one alone is named nowhere. In a
     workspace the menu and "+ New" come from the capability report (an entry is absent without the right); under
     `/me` the menu is the person's own, there is no "+ New" and `back` is the way back to the workspace. The palette goes to pages and runs commands. An Admin page (`/org`, whose layout
     answers anyone but an organization administrator, and the workspace's own) loads its menu and header when it opens
     (`admin-area.ts`): "Admin" and the way back to the workspace in place of the workspace's name. The search and
     the palette stay, except in an organization's area that is apart from its workspaces. The page itself does not
     wait for them.
     The trial line comes with the cloud edition; the compute picker (workspace only) is UI1-7's (UI-D,
     `#lib/computes/ComputePicker.svelte`). -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- menu and "+ New" paths are built at run time through consolePath (nav.ts), which applies the base as resolve() does; most of their pages ship in later PRs */
  import { afterNavigate, goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { type Component, tick, type Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { setWorkspaceRead, severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { capabilitiesQuery, meQuery, workspacesQuery } from "#lib/session.ts";
  import { applyTheme, asTheme } from "#lib/theme.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import SupportId from "#lib/states/SupportId.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { place } from "#lib/ui/place.ts";
  import Dropdown from "./Dropdown.svelte";
  import { consolePath, loadPart, openPath } from "#lib/nav.ts";
  import { groupLabel, menuLabel } from "./labels";
  import { PROPOSAL_EVENTS, REQUEST_EVENTS, requestsWaitingQuery, waitingQuery } from "./waits.ts";
  import {
    type Area,
    currentEntry,
    flatPages,
    ME_MENU,
    type MenuEntry,
    newKinds,
    shownMenu,
    workspaceBase,
  } from "./menu";

  let { area, back, children }: { area: Area; back?: Snippet; children: Snippet } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const ws = $derived(area.kind === "workspace" ? area.ws : undefined);
  const workspaces = createQuery(workspacesQuery);
  // Before the pages render, so a page that opens with the list already read never shows a name for a moment.
  $effect.pre(() => setWorkspaceRead({ data: workspaces.data, isError: workspaces.isError }));
  /** The one workspace there is, whose Admin pages and the organization's are one area. */
  const only = $derived(severalWorkspaces() === false ? workspaces.data?.items[0]?.name : undefined);
  const adminWs = $derived(ws ?? (area.kind === "org" ? only : undefined));
  const caps = createQuery(() => ({ ...capabilitiesQuery(adminWs ?? ""), enabled: adminWs !== undefined }));
  // A server that does not serve the report (404) names no capabilities: the whole menu shows, each page answering
  // for itself.
  const capsUnknown = $derived(isNotServed(caps.error));

  const computePicker = () => import("#lib/computes/ComputePicker.svelte");

  let navOpen = $state(false);
  let menuButton: HTMLButtonElement | undefined = $state();
  let drawer: HTMLElement | undefined = $state();
  /** The menu button of a phone: the drawer opens with its first entry in focus, and closes when focus leaves it. */
  async function toggleNav() {
    navOpen = !navOpen;
    if (!navOpen) return;
    await tick();
    drawer?.querySelector<HTMLElement>("a, button")?.focus();
  }
  function leftNav(e: FocusEvent) {
    const to = e.relatedTarget;
    if (navOpen && to instanceof Node && to !== menuButton && !drawer?.contains(to)) navOpen = false;
  }
  let paletteOpen = $state(false);
  let paletteSeen = $state(false);
  let paletteFailed = $state(false);
  const palette = () =>
    import("./Palette.svelte").catch((error: unknown) => {
      paletteFailed = true;
      throw error;
    });
  $effect(() => {
    if (paletteOpen) paletteSeen = true;
  });
  afterNavigate(() => {
    navOpen = false;
    // Its message is about the page it was asked for on; the next page is whole.
    if (paletteFailed) paletteSeen = paletteOpen = paletteFailed = false;
  });

  /** With one workspace, its Admin entry also leads to the pages of the installation. */
  const installation = $derived((me.data?.organization_admin ?? false) && severalWorkspaces() === false);
  // The Admin area's menu and header. Until they are there, a workspace's page has the workspace's menu.
  const ids = $derived(capsUnknown ? undefined : (caps.data?.menu ?? []));
  const onAdminPage = $derived(
    area.kind === "org" || /\/w\/\[ws\]\/(access|usage|audit|settings)(\/|$)/.test(page.route.id ?? ""),
  );
  let part = $state.raw<typeof import("./admin-area.ts") | undefined>();
  let partFailed = $state(false);
  const adminPart = async () => {
    part = await import("./admin-area.ts");
    return { default: part.AdminHead };
  };
  $effect(() => {
    if (onAdminPage && !part) loadPart(adminPart).catch(() => (partFailed = true));
  });
  const adminEntries = $derived(
    onAdminPage
      ? part?.adminEntries({
          ws,
          only,
          ids,
          org: me.data?.organization_admin ?? false,
          several: severalWorkspaces(),
          route: page.route.id ?? "",
          search: page.url.search,
        })
      : undefined,
  );
  const inAdmin = $derived(area.kind === "org" || adminEntries !== undefined);
  // The workspace's own menu, which the palette has on its Admin pages too.
  const pages = $derived(shownMenu(ids, undefined, installation));
  // The organization's area has no palette, unless it is the only workspace's too.
  const hasPalette = $derived(area.kind !== "org" || only !== undefined);
  // The menu's entries and the path they are under.
  const nav = $derived.by((): { root: string; entries: readonly MenuEntry[] } => {
    if (ws !== undefined) return { root: workspaceBase(ws), entries: adminEntries ?? pages };
    if (area.kind === "org") return { root: "/org", entries: adminEntries ?? [] };
    return { root: "/me", entries: ME_MENU };
  });
  const base = $derived(consolePath(nav.root));
  const kinds = $derived(ws === undefined ? [] : newKinds(caps.data?.create));
  /**
   * The entries of a menu, loaded before it first opens so that it opens whole, with its first entry in focus. When
   * they do not load, the menu opens and says so (`Lazy`).
   */
  interface Entries<P extends Record<string, unknown>> {
    load: () => Promise<{ default: Component<P> }>;
    readonly Part: Component<P> | undefined;
    ready: () => Promise<void>;
  }
  function entriesOf<P extends Record<string, unknown>>(load: Entries<P>["load"]): Entries<P> {
    let Part: Component<P> | undefined = $state.raw();
    return {
      load,
      get Part() {
        return Part;
      },
      ready: async () => {
        Part ??= (await loadPart(load).catch(() => undefined))?.default;
      },
    };
  }
  const create = entriesOf(() => import("./NewItems.svelte"));
  const user = entriesOf(() => import("./UserItems.svelte"));
  // No word when the list of keys does not load: nothing on the page needs it.
  const showKeys = () =>
    loadPart(() => import("./key-list.ts")).then(
      (k) => k.showKeyList(!!newMenu),
      () => {},
    );
  let newMenu: ReturnType<typeof Dropdown> | undefined = $state();

  const others = $derived((workspaces.data?.items ?? []).some((w) => w.name !== ws));

  // How many requests wait for an answer, on the entry whose page lists them.
  const asksWait = $derived(nav.entries.some((e) => e.pages?.some((p) => p.id === "approvals")) && !capsUnknown);
  const waiting = createQuery(() => ({ ...waitingQuery(ws ?? ""), enabled: ws !== undefined && asksWait }));
  const live = getLive();
  $effect(() => (asksWait ? live?.watch([...PROPOSAL_EVENTS]) : undefined));
  // The access requests count too: the first page is enough here.
  const requestsWait = $derived(
    ACCESS_REQUESTS_SERVED && caps.isSuccess && nav.entries.some((e) => e.id === "requests"),
  );
  const requests = createQuery(() => ({
    ...requestsWaitingQuery(ws ?? "", me.data?.id ?? ""),
    enabled: ws !== undefined && me.isSuccess && requestsWait,
  }));
  $effect(() => (requestsWait ? live?.watch(REQUEST_EVENTS) : undefined));
  const waits = $derived((waiting.data ?? 0) + (requests.data?.count ?? 0));

  const label = $derived(adminEntries && part ? part.adminLabel : menuLabel);
  const current = $derived(
    adminEntries && part
      ? part.adminCurrent(adminEntries, page.url.pathname)
      : currentEntry(page.url.pathname, base, nav.entries, page.url.search),
  );
  const areaName = $derived(inAdmin ? m.areaOrganization() : m.areaMe());
  const named = $derived(severalWorkspaces() ? ws : undefined);
  const theme = $derived(asTheme(me.data?.theme));
  const initials = $derived(
    (me.data?.name ?? "")
      .split(/\s+/)
      .filter(Boolean)
      .slice(0, 2)
      .map((w) => w[0]?.toUpperCase())
      .join(""),
  );

  $effect(() => applyTheme(theme));
  $effect(() => setTimeZone(me.data?.time_zone));

  let signOutError: Error | undefined = $state();
  const signOutFailed = (error: Error | undefined) => (signOutError = error);

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape" && navOpen) {
      navOpen = false;
      menuButton?.focus();
    }
    if (!hasPalette) return;
    const command = e.ctrlKey || e.metaKey;
    if (command && e.key.toLowerCase() === "k") {
      e.preventDefault();
      paletteOpen = true;
    }
    if (command || e.altKey) return;
    // Not `e.target`: a code editor is in a shadow root, and its host is all that the window is told.
    const t = e.composedPath()[0];
    if (t instanceof Element && t.closest("input, textarea, select, [contenteditable]:not([contenteditable=false])")) {
      return; // Typing.
    }
    if (e.key === "/") {
      e.preventDefault();
      paletteOpen = true;
    } else if (e.key === "?" || (e.key === "n" && newMenu)) {
      // Not over an open dialog, help text or menu: the key is theirs.
      if (document.querySelector('dialog[open], :modal, :popover-open, [role="menu"]')) return;
      e.preventDefault();
      void (e.key === "?" ? showKeys() : newMenu?.show());
    }
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet entries<P extends Record<string, unknown>>(menu: Entries<P>, props: P)}
  {#if menu.Part}
    <menu.Part {...props} />
  {:else}
    <Lazy load={menu.load}>
      {#snippet children(Part)}<Part {...props} />{/snippet}
    </Lazy>
  {/if}
{/snippet}

<a class="k-skip" href="#main">{m.skipToContent()}</a>
<div class="k-app" data-nav={navOpen ? "open" : undefined}>
  <header class="k-top">
    <div class="k-top-side">
      <button
        class="k-btn k-btn--icon k-menu-btn"
        aria-label={navOpen ? m.menuClose() : m.menuOpen()}
        aria-expanded={navOpen}
        aria-controls="k-nav"
        bind:this={menuButton}
        onclick={toggleNav}
      >
        <Icon name="menu" />
      </button>
      <div class="k-brand">
        <svg class="k-mark" viewBox="-12 -12 714 609" aria-hidden="true">
          <path class="s" d="M0 0H212V50L0 262Z" /><path class="s" d="M0 420L420 0H620L35 585H0Z" /><path
            class="b"
            d="M298 432L425 305L688 568L671 585H451Z"
          />
        </svg>
        {#if inAdmin}
          {#if part}<part.AdminHead ws={adminWs} />{:else}<span class="k-area">{areaName}</span>{/if}
        {:else}
          {#if ws === undefined}
            <span class="k-ws k-ws--area" title={areaName}>{areaName}</span>
          {:else if named !== undefined}
            <span class="k-ws k-ws--menu" title={named}>{named}</span>
          {/if}
          {@render back?.()}
        {/if}
      </div>
    </div>
    {#if hasPalette}
      <button class="k-search" aria-label={m.commandsPlaceholder()} onclick={() => (paletteOpen = true)}>
        <Icon name="search" small /><span class="ph">{m.commandsPlaceholder()}</span><kbd>/</kbd>
      </button>
    {/if}
    <span class="spacer"></span>
    <div class="k-top-side">
      {#if ws !== undefined}
        <!-- Loaded after the page, like the computes it lists. Without it the page still works: no word on a failure. -->
        {#await loadPart(computePicker) then { default: ComputePicker }}<ComputePicker {ws} />{:catch}{/await}
      {/if}
      {#if kinds.length}
        <Dropdown label={m.newMenu()} buttonClass="k-btn k-new" ready={create.ready} bind:this={newMenu}>
          {#snippet button()}<Icon name="plus" /><span class="t">{m.newMenu()}</span>{/snippet}
          {#snippet items(close)}
            {@render entries(create, { kinds, base, close })}
          {/snippet}
        </Dropdown>
      {/if}
      <Dropdown
        label={m.profile({ name: me.data?.name ?? "" })}
        buttonClass="k-btn k-btn--icon k-avatar-btn"
        ready={user.ready}
      >
        {#snippet button()}<span class="k-avatar" aria-hidden="true" data-initials={initials}></span>{/snippet}
        {#snippet items(close)}
          {@render entries(user, { ws, base, close, signOutFailed })}
        {/snippet}
      </Dropdown>
    </div>
  </header>
  <nav
    class="k-nav"
    id="k-nav"
    aria-label={ws === undefined || inAdmin ? areaName : m.navLabel()}
    bind:this={drawer}
    onfocusout={leftNav}
  >
    {#if named !== undefined}
      <div class="k-nav-ws" class:k-nav-ws--one={!others}>
        {#if others}
          <Dropdown
            label={m.workspaceChoose({ ws: named })}
            buttonClass="k-btn k-nav-ws-btn"
            place={(button, menu) => place(button, menu)}
          >
            {#snippet button()}
              <Icon name="layers" /><span class="t">{named}</span><Icon name="cd" small />
            {/snippet}
            {#snippet items(close)}
              {#each workspaces.data?.items ?? [] as w (w.id)}
                <a
                  role="menuitemradio"
                  aria-checked={w.name === ws}
                  href={consolePath(workspaceBase(w.name))}
                  onclick={close}
                >
                  {w.name}
                </a>
              {/each}
            {/snippet}
          </Dropdown>
        {:else}
          <Icon name="layers" /><span class="t" title={named}>{named}</span>
        {/if}
      </div>
    {/if}
    {#if partFailed && area.kind === "org"}
      <Lazy load={adminPart} />
    {/if}
    <ul>
      {#each nav.entries as e, i (e.id)}
        {@const heading = e.group === nav.entries[i - 1]?.group ? undefined : groupLabel(e.group)}
        {@const count = e.id === "requests" ? waits : 0}
        {#if heading}<li class="grp"><span>{heading}</span></li>{/if}
        <li>
          <a
            href={(e.root === undefined ? base : consolePath(e.root)) + e.path}
            aria-current={current === e.id ? "page" : undefined}
            aria-label={count
              ? `${label(e.id)}, ${requests.data?.more ? m.waitingMore({ count }) : m.waiting({ count })}`
              : label(e.id)}
          >
            <Icon name={e.icon} /><span class="t">{label(e.id)}</span>
            {#if count}<span class="count" aria-hidden="true">{count}{requests.data?.more ? "+" : ""}</span>{/if}
          </a>
        </li>
      {/each}
    </ul>
  </nav>
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="k-scrim" onclick={() => (navOpen = false)}></div>
  <main class="k-main" id="main" tabindex="-1">
    {#if signOutError}
      <div class="k-callout k-callout--err" role="alert">
        <Icon name="err" />
        <div>
          <p>{m.signOutFailed()}</p>
          {#if signOutError instanceof ApiError && signOutError.supportId}<SupportId id={signOutError.supportId} />{/if}
        </div>
      </div>
    {/if}
    {#if hasPalette && paletteSeen}
      <!-- Loaded when first opened, so the frame does not carry it; in the page, where its failure to load is read. -->
      <div class={{ "k-page": paletteFailed }}>
        <Lazy load={palette}>
          {#snippet children(Palette)}
            <Palette
              menu={flatPages(adminWs === undefined ? nav.entries : pages)}
              {kinds}
              label={menuLabel}
              {signOutFailed}
              base={adminWs === undefined ? base : consolePath(workspaceBase(adminWs))}
              ws={adminWs}
              me={me.data?.id}
              {client}
              go={(path) => void openPath(path, goto)}
              bind:open={paletteOpen}
            />
          {/snippet}
        </Lazy>
      </div>
    {/if}
    {@render children()}
  </main>
</div>
