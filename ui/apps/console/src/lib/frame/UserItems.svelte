<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The entries of the user menu: the person's own pages, Admin, the theme and signing out. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- consolePath (nav.ts) applies the base as resolve() does */
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import { meQuery } from "#lib/session.ts";
  import { asTheme, THEMES } from "#lib/theme.ts";
  import { setTheme, signOut, themeLabel } from "./account.ts";

  let { close, signOutFailed }: { close: () => void; signOutFailed: (error: Error | undefined) => void } = $props();

  const client = useQueryClient();
  const me = createQuery(meQuery);
  const theme = $derived(asTheme(me.data?.theme));
</script>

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
  {m.signOutEverywhere()}
</button>
