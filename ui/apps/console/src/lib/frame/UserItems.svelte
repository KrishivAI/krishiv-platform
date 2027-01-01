<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The entries of the user menu: the person's own pages, Admin, the setup page, the documentation, the
     theme, signing out, the notices and the versions. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- consolePath (nav.ts), which also builds `base`, applies the base as resolve() does */
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import * as user from "#lib/i18n/gen/usermenu.ts";
  import { consolePath } from "#lib/nav.ts";
  import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
  import { meQuery, versionQuery } from "#lib/session.ts";
  import { asTheme, THEMES } from "#lib/theme.ts";
  import { setTheme, signOut, themeLabel } from "./account.ts";

  let {
    ws,
    base,
    close,
    signOutFailed,
  }: {
    ws: string | undefined;
    /** The path of the workspace's pages; of no use without `ws`. */
    base: string;
    close: () => void;
    signOutFailed: (error: Error | undefined) => void;
  } = $props();

  /** The product's documentation, on its own site. */
  const DOCS = "https://krishiv.ai/docs";

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const version = createQuery(versionQuery);
  const theme = $derived(asTheme(me.data?.theme));
</script>

{#if me.data}<div class="lbl">{me.data.email}</div>{/if}
<a role="menuitem" href={consolePath("/me")} onclick={close}>{m.myProfile()}</a>
<a role="menuitem" href={consolePath("/me/tokens")} onclick={close}>{m.myTokens()}</a>
{#if me.data?.organization_admin}
  <a role="menuitem" href={ws === undefined ? consolePath("/org") : `${base}/settings`} onclick={close}>
    {m.areaOrganization()}
  </a>
{/if}
<hr />
{#if ONBOARDING_SERVED && ws !== undefined}
  <a role="menuitem" href={`${base}/onboarding`} onclick={close}>{user.helpSetup()}</a>
{/if}
<a role="menuitem" href={DOCS} target="_blank" rel="noopener" onclick={close}>{user.docs()}</a>
<hr />
<div role="group" aria-label={user.theme()}>
  <div class="lbl" aria-hidden="true">{user.theme()}</div>
  {#each THEMES as t (t)}
    <button
      role="menuitemradio"
      aria-checked={t === theme}
      onclick={() => {
        close();
        void setTheme(client, t);
      }}
    >
      {themeLabel(t)}
    </button>
  {/each}
</div>
<hr />
<button role="menuitem" onclick={() => signOut(client, false, signOutFailed)}>{m.signOut()}</button>
<button role="menuitem" class="danger" onclick={() => signOut(client, true, signOutFailed)}>
  {user.signOutEverywhere()}
</button>
<hr />
<a role="menuitem" href="/THIRD-PARTY-NOTICES.txt" target="_blank" rel="noopener" onclick={close}>
  {user.helpNotices()}
</a>
{#if version.data}
  <div class="lbl">{user.helpVersions({ platform: version.data.platform, api: version.data.api })}</div>
{/if}
