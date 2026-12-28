<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of every signed-in page (UI6): top bar with the workspace's name,
     search, + New, help and the user menu (own pages, Admin, theme, sign out); the menu, an icon rail under 1280 px and a drawer under 768 px, with the
     workspace at its top, where a person in several changes it. In a
     workspace the menu and "+ New" come from the capability report (an entry is absent without the right); under
     `/me` the menu is the person's own, there is no "+ New" and `back` is the way back to the workspace. The palette goes to pages and runs commands. The Admin area (`/org`, organization administrators
     only: its layout answers anyone else) gives its own `head` (`AdminHead.svelte`) instead: "Admin · {organization}" and the way back to
     the workspace in place of the workspace's name, and no search, palette, compute picker or "+ New".
     The trial line comes with the cloud edition; the compute picker (workspace only) is UI1-7's (UI-D,
     `#lib/computes/ComputePicker.svelte`). -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- menu and "+ New" paths are built at run time through consolePath (nav.ts), which applies the base as resolve() does; most of their pages ship in later PRs */
  import { afterNavigate, goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick, type Snippet } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { setWorkspaceRead, severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { capabilitiesQuery, meQuery, versionQuery, workspacesQuery } from "#lib/session.ts";
  import { applyTheme, asTheme, type Theme, THEMES } from "#lib/theme.ts";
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

  let { area, head, back, children }: { area: Area; head?: Snippet; back?: Snippet; children: Snippet } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const ws = $derived(area.kind === "workspace" ? area.ws : undefined);
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws ?? ""), enabled: ws !== undefined }));
  const version = createQuery(versionQuery);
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
  // The menu's entries and the path they are under.
  const nav = $derived.by((): { root: string; entries: readonly MenuEntry[] } => {
    if (ws !== undefined)
      return {
        root: workspaceBase(ws),
        entries:
          (area.kind === "workspace" ? area.menu : undefined) ??
          shownMenu(capsUnknown ? undefined : (caps.data?.menu ?? []), undefined, installation),
      };
    if (area.kind === "org") return { root: "/org", entries: area.menu };
    return { root: "/me", entries: ME_MENU };
  });
  const base = $derived(consolePath(nav.root));
  const kinds = $derived(ws === undefined ? [] : newKinds(caps.data?.create));
  // The entries of "+ New", loaded before the menu first opens so that it opens whole, with its first entry in focus.
  // When they do not load, the menu opens and says so (`Lazy`).
  const newItems = () => import("./NewItems.svelte");
  let NewItems: Awaited<ReturnType<typeof newItems>>["default"] | undefined = $state.raw();
  const readyNew = async () => {
    NewItems ??= (await loadPart(newItems).catch(() => undefined))?.default;
  };
  // No word when the list of keys does not load: nothing on the page needs it.
  const showKeys = () =>
    loadPart(() => import("./key-list.ts")).then(
      (k) => k.showKeyList(!!newMenu),
      () => {},
    );
  let newMenu: ReturnType<typeof Dropdown> | undefined = $state();

  const workspaces = createQuery(workspacesQuery);
  // Before the pages render, so a page that opens with the list already read never shows a name for a moment.
  $effect.pre(() => setWorkspaceRead({ data: workspaces.data, isError: workspaces.isError }));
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

  const label = $derived(area.kind === "me" ? menuLabel : (area.label ?? menuLabel));
  const current = $derived(currentEntry(page.url.pathname, base, nav.entries, consolePath, page.url.search));
  const areaName = $derived(head ? m.areaOrganization() : (ws ?? m.areaMe()));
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

  async function setTheme(next: Theme) {
    const version = me.data?.version;
    if (version === undefined || next === theme) return;
    applyTheme(next);
    try {
      const updated = body(
        await api.PATCH("/api/v1/me", { params: { header: ifMatch(version) }, body: { theme: next } }),
      );
      client.setQueryData(keys.me(), updated);
    } catch {
      // Not saved (a conflict, the server down): the page keeps the old theme, as the server has it.
      applyTheme(theme);
      void client.invalidateQueries({ queryKey: keys.me() });
    }
  }

  let signOutError: ApiError | Error | undefined = $state();

  /**
   * Signs out, then loads the sign-in page from the server, so nothing of the session stays in this tab's memory. It
   * leaves only once the server ended the session (or answers `401`: there was none); a failed call keeps the page
   * and says the session is still open, with the support id.
   */
  async function signOut(everywhere: boolean) {
    signOutError = undefined;
    try {
      if (everywhere) await api.POST("/api/v1/me/sessions:revoke-all");
      else await api.POST("/api/v1/auth/sign-out");
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 401)) {
        signOutError = e instanceof Error ? e : new Error(String(e));
        return;
      }
    }
    client.clear();
    location.assign(consolePath("/login"));
  }

  function themeLabel(t: Theme): string {
    switch (t) {
      case "light":
        return m.themeLight();
      case "dark":
        return m.themeDark();
      default:
        return m.themeSystem();
    }
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape" && navOpen) {
      navOpen = false;
      menuButton?.focus();
    }
    if (head) return; // The Admin area: no palette there.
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

<a class="k-skip" href="#main">{m.skipToContent()}</a>
<div class="k-app" data-nav={navOpen ? "open" : undefined}>
  <header class="k-top">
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
      {#if head}
        {@render head()}
      {:else}
        <span class={["k-ws", ws === undefined ? "k-ws--area" : "k-ws--menu"]} title={areaName}>{areaName}</span>
        {@render back?.()}
      {/if}
    </div>
    {#if !head}
      <button class="k-search" aria-label={m.commandsPlaceholder()} onclick={() => (paletteOpen = true)}>
        <Icon name="search" small /><span class="ph">{m.commandsPlaceholder()}</span><kbd>/</kbd>
      </button>
    {/if}
    <span class="spacer"></span>
    {#if ws !== undefined}
      <!-- Loaded after the page, like the computes it lists. Without it the page still works: no word on a failure. -->
      {#await loadPart(computePicker) then { default: ComputePicker }}<ComputePicker {ws} />{:catch}{/await}
    {/if}
    {#if kinds.length}
      <Dropdown label={m.newMenu()} buttonClass="k-btn k-new" ready={readyNew} bind:this={newMenu}>
        {#snippet button()}<Icon name="plus" /><span class="t">{m.newMenu()}</span>{/snippet}
        {#snippet items(close)}
          {#if NewItems}
            <NewItems {kinds} {base} {close} />
          {:else}
            <Lazy load={newItems}>
              {#snippet children(Items)}<Items {kinds} {base} {close} />{/snippet}
            </Lazy>
          {/if}
        {/snippet}
      </Dropdown>
    {/if}
    <Dropdown label={m.help()}>
      {#snippet button()}<Icon name="help" />{/snippet}
      {#snippet items(close)}
        <div class="lbl">
          {version.data ? m.helpVersions({ platform: version.data.platform, api: version.data.api }) : m.help()}
        </div>
        {#if ONBOARDING_SERVED && ws !== undefined}
          <a role="menuitem" href={`${base}/onboarding`} onclick={close}>{m.helpSetup()}</a>
        {/if}
        {#if !head}
          <button
            role="menuitem"
            onclick={() => {
              close();
              paletteOpen = true;
            }}
          >
            {m.commandsPlaceholder()}
          </button>
        {/if}
        <a role="menuitem" href="/THIRD-PARTY-NOTICES.txt" target="_blank" rel="noopener" onclick={close}>
          {m.helpNotices()}
        </a>
      {/snippet}
    </Dropdown>
    <Dropdown label={m.profile({ name: me.data?.name ?? "" })} buttonClass="k-btn k-btn--icon k-avatar-btn">
      {#snippet button()}<span class="k-avatar" aria-hidden="true" data-initials={initials}></span>{/snippet}
      {#snippet items(close)}
        {#if me.data}<div class="lbl">{me.data.email}</div>{/if}
        <a role="menuitem" href={consolePath("/me")} onclick={close}>{m.myProfile()}</a>
        <a role="menuitem" href={consolePath("/me/tokens")} onclick={close}>{m.myTokens()}</a>
        {#if me.data?.organization_admin}
          <a role="menuitem" href={consolePath("/org")} onclick={close}>{m.areaOrganization()}</a>
        {/if}
        <hr />
        <div role="group" aria-label={m.theme()}>
          <div class="lbl" aria-hidden="true">{m.theme()}</div>
          {#each THEMES as t (t)}
            <button
              role="menuitemradio"
              aria-checked={t === theme}
              onclick={() => {
                close();
                void setTheme(t);
              }}
            >
              {themeLabel(t)}
            </button>
          {/each}
        </div>
        <hr />
        <button role="menuitem" onclick={() => signOut(false)}>{m.signOut()}</button>
        <button role="menuitem" class="danger" onclick={() => signOut(true)}>{m.signOutEverywhere()}</button>
      {/snippet}
    </Dropdown>
  </header>
  <nav
    class="k-nav"
    id="k-nav"
    aria-label={ws === undefined || head ? areaName : m.navLabel()}
    bind:this={drawer}
    onfocusout={leftNav}
  >
    {#if ws !== undefined}
      <div class="k-nav-ws" class:k-nav-ws--one={!others}>
        {#if others}
          <Dropdown
            label={m.workspaceChoose({ ws })}
            buttonClass="k-btn k-nav-ws-btn"
            place={(button, menu) => place(button, menu)}
          >
            {#snippet button()}
              <Icon name="layers" /><span class="t">{ws}</span><Icon name="cd" small />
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
          <Icon name="layers" /><span class="t" title={ws}>{ws}</span>
        {/if}
      </div>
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
    {#if !head && paletteSeen}
      <!-- Loaded when first opened, so the frame does not carry it; in the page, where its failure to load is read. -->
      <div class={{ "k-page": paletteFailed }}>
        <Lazy load={palette}>
          {#snippet children(Palette)}
            <Palette
              menu={flatPages(nav.entries)}
              {kinds}
              {label}
              {themeLabel}
              {setTheme}
              {signOut}
              {base}
              {ws}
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
