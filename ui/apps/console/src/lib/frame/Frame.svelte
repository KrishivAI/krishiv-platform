<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of every signed-in page: the top bar with the organization's name, the search and the user menu; the
     menu, which is the same on every page (a rail of icons with their names, a bar at the bottom of a phone, with
     "More" for the entries it has no room for); and the sections a page puts beside itself (`sections.svelte.ts`).
     The menu comes from the workspace's capability report (an entry is absent without the right). Under `/org` and `/me`
     it is that of the workspace used last. Where there are several workspaces the top bar has the choice of one
     (`several.svelte.ts`): one alone is named nowhere. The pages of the settings have their own menu in the left
     section (`AreaMenu.svelte`). The search goes to pages and runs commands; an organization's area that is apart from its
     workspaces has none.
     The trial line comes with the cloud edition. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the menu's paths are built at run time through consolePath (nav.ts), which applies the base as resolve() does */
  import { afterNavigate, beforeNavigate, goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { Component, Snippet } from "svelte";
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
  import { backTo } from "./back-to.ts";
  import Dropdown from "./Dropdown.svelte";
  import { consolePath, loadPart, openPath } from "#lib/nav.ts";
  import { menuLabel } from "./labels";
  import { organizationQuery } from "./organization.ts";
  import { sections, showSection } from "./sections.svelte.ts";
  import { PROPOSAL_EVENTS, REQUEST_EVENTS, requestsWaitingQuery, waitingQuery } from "./waits.ts";
  import { type Area, currentEntry, flatPages, ME_MENU, newKinds, ON_PHONE, shownMenu, workspaceBase } from "./menu";

  let { area, children }: { area: Area; children: Snippet } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const ws = $derived(area.kind === "workspace" ? area.ws : undefined);
  const workspaces = createQuery(workspacesQuery);
  // Before the pages render, so a page that opens with the list already read never shows a name for a moment.
  $effect.pre(() => setWorkspaceRead({ data: workspaces.data, isError: workspaces.isError }));
  /** The workspace whose menu this is. */
  const menuWs = $derived(ws ?? backTo(workspaces.data));
  const several = $derived(severalWorkspaces());
  /** The workspace whose pages the palette has: none under `/me` and in an organization's area of its own. */
  const paletteWs = $derived(ws ?? (area.kind === "org" && several === false ? menuWs : undefined));
  const organization = createQuery(organizationQuery);
  const caps = createQuery(() => ({ ...capabilitiesQuery(menuWs ?? ""), enabled: menuWs !== undefined }));
  // A server that does not serve the report (404) names no capabilities: the whole menu shows, each page answering
  // for itself.
  const capsUnknown = $derived(isNotServed(caps.error));

  let app: HTMLElement | undefined = $state();
  let moreButton: HTMLButtonElement | undefined = $state();
  /** A phone's "More", in the place of the page. */
  let more = $state(false);
  let paletteOpen = $state(false);
  let paletteSeen = $state(false);
  let paletteFailed = $state(false);
  const palette = () =>
    import("./Palette.svelte").catch((error: unknown) => {
      paletteFailed = true;
      throw error;
    });
  $effect(() => {
    if (paletteOpen) paletteSeen = !(more = false);
  });
  // A page that stops the move, to ask about what is not saved, asks in itself: it comes back into sight.
  beforeNavigate(({ complete }) => void complete.catch(() => (more = false)));
  afterNavigate(() => {
    more = false;
    // Its message is about the page it was asked for on; the next page is whole.
    if (paletteFailed) paletteSeen = paletteOpen = paletteFailed = false;
  });

  const organizationAdmin = $derived(me.data?.organization_admin ?? false);
  const ids = $derived(capsUnknown ? undefined : (caps.data?.menu ?? []));
  // With one workspace, its Settings also hold the pages of the installation.
  const pages = $derived(shownMenu(ids, undefined, organizationAdmin && several === false));
  const base = $derived(consolePath(workspaceBase(menuWs ?? "")));
  const current = $derived(
    area.kind === "org" ? "admin" : ws && currentEntry(page.url.pathname, base, pages, page.url.search),
  );
  const hasPalette = $derived(area.kind !== "org" || paletteWs !== undefined);
  const kinds = $derived(ws === undefined ? [] : newKinds(caps.data?.create));

  const settings = $derived({
    ws: area.kind === "org" && several !== false ? undefined : menuWs,
    ids,
    org: organizationAdmin,
    several,
  });
  const areaName = $derived(area.kind === "me" ? m.areaMe() : current === "admin" ? m.menuSettings() : undefined);
  showSection("left", () => (areaName === undefined ? undefined : { label: areaName, body: areaMenu }));
  const loadSections = () => import("./section-parts.ts");
  const hasSection = $derived(!!(sections.left || sections.right));
  /** Read once for both sections and their buttons, and only for a page that has one. It hangs on the yes or no alone: a
   *  new promise builds the sections again, and a field in one loses the focus when its page changes the heading. */
  const sectionParts = $derived(hasSection ? loadPart(loadSections) : undefined);
  const sayFailure = () => loadSections().then((all) => ({ default: all }));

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
  const user = entriesOf(() => import("./UserItems.svelte"));
  // No word when the list of keys does not load: nothing on the page needs it.
  const showKeys = () =>
    loadPart(() => import("./key-list.ts")).then(
      (k) => k.showKeyList(),
      () => {},
    );

  const others = $derived((workspaces.data?.items ?? []).some((w) => w.name !== menuWs));

  const has = (id: string) => pages.some((e) => e.pages?.some((p) => p.id === id));
  // How many requests wait for an answer, on the entry whose page lists them. The changes that agents ask for are among
  // them for whoever may answer those.
  const asksWait = $derived(
    ws !== undefined && has("requests") && !capsUnknown && (caps.data?.menu.includes("approvals") ?? false),
  );
  const waiting = createQuery(() => ({ ...waitingQuery(ws ?? ""), enabled: asksWait }));
  const live = getLive();
  $effect(() => (asksWait ? live?.watch([...PROPOSAL_EVENTS]) : undefined));
  // The access requests count too: the first page is enough here.
  const requestsWait = $derived(ACCESS_REQUESTS_SERVED && ws !== undefined && caps.isSuccess && has("requests"));
  const requests = createQuery(() => ({
    ...requestsWaitingQuery(ws ?? "", me.data?.id ?? ""),
    enabled: me.isSuccess && requestsWait,
  }));
  $effect(() => (requestsWait ? live?.watch(REQUEST_EVENTS) : undefined));
  const waits = $derived((waiting.data ?? 0) + (requests.data?.count ?? 0));

  const waitsText = $derived(
    waits ? (requests.data?.more ? m.waitingMore({ count: waits }) : m.waiting({ count: waits })) : "",
  );

  /** The workspace that the top bar names: only where there are several, and not in the organization's own area. */
  const named = $derived(several && area.kind !== "org" ? menuWs : undefined);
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
    if (e.key === "Escape" && more) {
      more = false;
      moreButton?.focus();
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
    } else if (e.key === "?") {
      // Not over an open dialog, help text or menu: the key is theirs.
      if (document.querySelector('dialog[open], :modal, :popover-open, [role="menu"]')) return;
      e.preventDefault();
      void showKeys();
    }
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet areaMenu()}
  <Lazy load={() => import("./AreaMenu.svelte")}>
    {#snippet children(AreaMenu)}
      <AreaMenu settings={area.kind === "me" ? undefined : settings} />
    {/snippet}
  </Lazy>
{/snippet}

{#snippet section(side: "left" | "right")}
  {@const of = sections[side]}
  {#if of}{#await sectionParts then parts}{#if parts}<parts.Section {side} {of} {app} />{/if}{:catch}{/await}{/if}
{/snippet}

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
<div
  class="k-app"
  bind:this={app}
  data-left={sections.left && ""}
  data-right={sections.right && ""}
  data-more={more ? "" : undefined}
>
  <header class="k-top">
    <div class="k-top-side k-brand">
      <svg class="k-mark" viewBox="-12 -12 714 609" aria-hidden="true">
        <path class="s" d="M0 0H212V50L0 262Z" /><path class="s" d="M0 420L420 0H620L35 585H0Z" /><path
          class="b"
          d="M298 432L425 305L688 568L671 585H451Z"
        />
      </svg>
      {#if named !== undefined && others}
        <Dropdown label={m.workspaceChoose({ ws: named })} buttonClass="k-btn k-btn--ghost k-org">
          {#snippet button()}<span class="t">{named}</span><Icon name="cd" small />{/snippet}
          {#snippet items(close)}
            {#each workspaces.data?.items ?? [] as w (w.id)}
              <a
                role="menuitemradio"
                aria-checked={w.name === menuWs}
                href={consolePath(workspaceBase(w.name))}
                onclick={close}
              >
                {w.name}
              </a>
            {/each}
          {/snippet}
        </Dropdown>
      {:else}
        {@const name = named ?? organization.data?.name}
        {#if name}<span class="k-org" title={name}><span class="t">{name}</span></span>{/if}
      {/if}
    </div>
    {#if hasPalette}
      <button class="k-search" aria-label={m.commandsPlaceholder()} onclick={() => (paletteOpen = true)}>
        <Icon name="search" small /><span class="ph">{m.commandsPlaceholder()}</span><kbd>/</kbd>
      </button>
    {/if}
    <div class="k-top-side k-top-end">
      {#await sectionParts then parts}{#if parts}<parts.SectionButtons />{/if}{:catch}{/await}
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
  <nav class="k-nav" aria-label={m.navLabel()}>
    <ul>
      {#each pages as e (e.id)}
        {@const said = e.id === "activity" ? waitsText : ""}
        <li class={["k-nav-i", !ON_PHONE.has(e.id) && "k-nav-i--more"]}>
          <a
            href={(e.root === undefined ? base : consolePath(e.root)) + e.path}
            aria-current={current === e.id ? "page" : undefined}
            aria-label={said ? `${menuLabel(e.id)}, ${said}` : undefined}
          >
            <Icon name={e.icon} /><span class="t">{menuLabel(e.id)}</span>
            {#if said}<span class="count" aria-hidden="true">{waits}{requests.data?.more ? "+" : ""}</span>{/if}
          </a>
        </li>
      {/each}
      <li class="k-nav-i k-nav-phone">
        <button
          class={{ on: more || (current !== undefined && !ON_PHONE.has(current)) }}
          aria-expanded={more}
          bind:this={moreButton}
          onclick={() => (more = !more)}
        >
          <Icon name="menu" /><span class="t">{m.menuMore()}</span>
        </button>
      </li>
    </ul>
  </nav>
  {@render section("left")}
  {#if more}
    <div class="k-more">
      <Lazy load={() => import("./More.svelte")}>
        {#snippet children(More)}
          <More entries={pages.filter((e) => !ON_PHONE.has(e.id))} {base} {settings} waits={waitsText} />
        {/snippet}
      </Lazy>
    </div>
  {/if}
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
              menu={paletteWs === undefined ? ME_MENU : flatPages(pages)}
              {kinds}
              label={menuLabel}
              {signOutFailed}
              base={paletteWs === undefined ? consolePath("/me") : base}
              ws={paletteWs}
              me={me.data?.id}
              {client}
              go={(path) => void openPath(path, goto)}
              bind:open={paletteOpen}
            />
          {/snippet}
        </Lazy>
      </div>
    {/if}
    {#await sectionParts catch}<Lazy load={sayFailure} />{/await}
    {@render children()}
  </main>
  {@render section("right")}
</div>
