<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of every signed-in page (UI6): top bar with the switcher,
     search, + New, help, theme and profile; the menu, an icon rail under 1280 px and a drawer under 768 px. In a
     workspace the menu and "+ New" come from the capability report (an entry is absent without the right); under
     `/me` the menu is the person's own and there is no "+ New". The palette goes to pages and runs commands. The Admin area (`/org`, organization administrators
     only: its layout answers anyone else) gives its own `head` (`AdminHead.svelte`) instead: "Admin · {organization}" and the way back to
     the workspace in place of the switcher, and no search, palette, compute picker or "+ New".
     The trial line comes with the cloud edition; the compute picker (workspace only) is UI1-7's (UI-D,
     `#lib/computes/ComputePicker.svelte`). -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- menu and "+ New" paths are built at run time through consolePath (nav.ts), which applies the base as resolve() does; most of their pages ship in later PRs */
  import { afterNavigate, goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { setTimeZone } from "#lib/i18n/runtime.svelte.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery, meQuery, versionQuery, workspacesQuery } from "#lib/session.ts";
  import { applyTheme, asTheme, type Theme, THEMES } from "#lib/theme.ts";
  import ComputePicker from "#lib/computes/ComputePicker.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import SupportId from "#lib/states/SupportId.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Dropdown from "./Dropdown.svelte";
  import { consolePath, openPath } from "#lib/nav.ts";
  import { menuLabel, newLabel } from "./labels";
  import {
    allowed,
    type Area,
    type Command,
    currentEntry,
    ME_MENU,
    type MenuEntry,
    NEW_MENU,
    NEW_PAGES,
    WORKSPACE_MENU,
    WORKSPACE_PAGES,
    withPages,
    workspaceBase,
  } from "./menu";

  let { area, head, children }: { area: Area; head?: Snippet; children: Snippet } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const ws = $derived(area.kind === "workspace" ? area.ws : undefined);
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws ?? ""), enabled: ws !== undefined }));
  const version = createQuery(versionQuery);
  // A server that does not serve the report (404) names no capabilities: the whole menu shows, each page answering
  // for itself.
  const capsUnknown = $derived(isNotServed(caps.error));

  let navOpen = $state(false);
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

  // The menu's entries and the path they are under.
  const nav = $derived.by((): { root: string; entries: readonly MenuEntry[] } => {
    if (ws !== undefined)
      return {
        root: workspaceBase(ws),
        entries: withPages(
          capsUnknown ? WORKSPACE_MENU : allowed(WORKSPACE_MENU, caps.data?.menu, (e) => e.id),
          WORKSPACE_PAGES,
          (e) => e.id,
        ),
      };
    if (area.kind === "org") return { root: "/org", entries: area.menu };
    return { root: "/me", entries: ME_MENU };
  });
  const base = $derived(consolePath(nav.root));
  const creatable = $derived(
    ws === undefined
      ? []
      : withPages(
          allowed(NEW_MENU, caps.data?.create, (e) => e.create),
          NEW_PAGES,
          (e) => e.create,
        ),
  );
  const label = $derived(area.kind === "org" ? area.label : menuLabel);
  const current = $derived(currentEntry(page.url.pathname, base, nav.entries));
  const areaName = $derived(ws ?? (head ? m.areaOrganization() : m.areaMe()));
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

  const commands = $derived<Command[]>([
    ...nav.entries.map((e) => ({
      id: `go:${e.id}`,
      label: m.paletteGo({ page: label(e.id) }),
      run: () => void openPath(base + e.path, goto),
    })),
    ...creatable.map((e) => ({
      id: `new:${e.create}`,
      label: newLabel(e.create),
      run: () => void openPath(base + e.path, goto),
    })),
    ...THEMES.map((t) => ({
      id: `theme:${t}`,
      label: m.paletteTheme({ theme: themeLabel(t) }),
      run: () => setTheme(t),
    })),
    { id: "sign-out", label: m.signOut(), run: () => signOut(false) },
  ]);

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape" && navOpen) navOpen = false;
    if (head) return; // The Admin area: no palette there.
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      paletteOpen = true;
      return;
    }
    const t = e.target as HTMLElement | null;
    const typing = t?.closest("input, textarea, select, [contenteditable]:not([contenteditable=false])");
    if (e.key === "/" && !typing && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      paletteOpen = true;
    }
  }
</script>

<svelte:window onkeydown={onKey} />

{#snippet adminLink(close: () => void)}
  {#if me.data?.organization_admin}
    <a role="menuitem" href={consolePath("/org")} onclick={close}>{m.areaOrganization()}</a>
  {/if}
{/snippet}

<a class="k-skip" href="#main">{m.skipToContent()}</a>
<div class="k-app" data-nav={navOpen ? "open" : undefined}>
  <header class="k-top">
    <button
      class="k-btn k-btn--icon k-menu-btn"
      aria-label={navOpen ? m.menuClose() : m.menuOpen()}
      aria-expanded={navOpen}
      aria-controls="k-nav"
      onclick={() => (navOpen = !navOpen)}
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
        <Dropdown
          label={m.switcherLabel({ ws: areaName })}
          buttonClass={ws === undefined ? "k-switch k-switch--area" : "k-switch"}
          align="start"
        >
          {#snippet button()}<span class="lbl">{areaName}</span><Icon name="cd" small />{/snippet}
          {#snippet items(close)}
            {#if (workspaces.data?.items.length ?? 0) > 1}<div class="lbl">{m.switchWorkspaces()}</div>{/if}
            {#each workspaces.data?.items ?? [] as w (w.id)}
              <a
                role="menuitemradio"
                aria-checked={w.name === ws}
                href={consolePath(`/w/${encodeURIComponent(w.name)}`)}
                onclick={close}
              >
                {w.name}
              </a>
            {/each}
            {#if me.data?.organization_admin}<hr />{/if}
            {@render adminLink(close)}
          {/snippet}
        </Dropdown>
      {/if}
    </div>
    {#if !head}
      <button class="k-search" aria-label={m.commandsPlaceholder()} onclick={() => (paletteOpen = true)}>
        <Icon name="search" small /><span class="ph">{m.commandsPlaceholder()}</span><kbd>/</kbd>
      </button>
    {/if}
    <span class="spacer"></span>
    {#if ws !== undefined}<ComputePicker {ws} />{/if}
    {#if creatable.length}
      <Dropdown label={m.newMenu()} buttonClass="k-btn k-new">
        {#snippet button()}<Icon name="plus" /><span class="t">{m.newMenu()}</span>{/snippet}
        {#snippet items(close)}
          {#each creatable as e (e.create)}
            <a role="menuitem" href={base + e.path} onclick={close}>{newLabel(e.create)}</a>
          {/each}
        {/snippet}
      </Dropdown>
    {/if}
    <Dropdown label={m.help()}>
      {#snippet button()}<Icon name="help" />{/snippet}
      {#snippet items(close)}
        <div class="lbl">
          {version.data ? m.helpVersions({ platform: version.data.platform, api: version.data.api }) : m.help()}
        </div>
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
    <Dropdown label={m.theme()}>
      {#snippet button()}<Icon name={theme === "light" ? "sun" : theme === "dark" ? "moon" : "monitor"} />{/snippet}
      {#snippet items(close)}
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
      {/snippet}
    </Dropdown>
    <Dropdown label={m.profile({ name: me.data?.name ?? "" })} buttonClass="k-btn k-btn--icon k-avatar-btn">
      {#snippet button()}<span class="k-avatar" aria-hidden="true" data-initials={initials}></span>{/snippet}
      {#snippet items(close)}
        {#if me.data}<div class="lbl">{me.data.email}</div>{/if}
        <a role="menuitem" href={consolePath("/me")} onclick={close}>{m.myProfile()}</a>
        <a role="menuitem" href={consolePath("/me/tokens")} onclick={close}>{m.myTokens()}</a>
        {@render adminLink(close)}
        <hr />
        <button role="menuitem" onclick={() => signOut(false)}>{m.signOut()}</button>
        <button role="menuitem" class="danger" onclick={() => signOut(true)}>{m.signOutEverywhere()}</button>
      {/snippet}
    </Dropdown>
  </header>
  <nav class="k-nav" id="k-nav" aria-label={ws === undefined ? areaName : m.navLabel()}>
    <ul>
      {#each nav.entries as e, i (e.id)}
        {#if i > 0 && e.group !== nav.entries[i - 1]?.group}<li class="sep" aria-hidden="true"></li>{/if}
        <li>
          <a href={base + e.path} aria-current={current === e.id ? "page" : undefined} aria-label={label(e.id)}>
            <Icon name={e.icon} /><span class="t">{label(e.id)}</span>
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
            <Palette {commands} bind:open={paletteOpen} />
          {/snippet}
        </Lazy>
      </div>
    {/if}
    {@render children()}
  </main>
</div>
