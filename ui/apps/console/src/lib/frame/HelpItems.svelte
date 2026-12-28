<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The entries of the help menu: the versions, the setup page, the palette and the notices. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- `base` is built by consolePath (nav.ts), which applies the base as resolve() does */
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
  import { versionQuery } from "#lib/session.ts";

  let {
    ws,
    base,
    hasPalette,
    close,
    search,
  }: {
    ws: string | undefined;
    base: string;
    /** The organization's own area has no palette. */
    hasPalette: boolean;
    close: () => void;
    /** Opens the palette. */
    search: () => void;
  } = $props();

  const version = createQuery(versionQuery);
</script>

<div class="lbl">
  {version.data ? m.helpVersions({ platform: version.data.platform, api: version.data.api }) : m.help()}
</div>
{#if ONBOARDING_SERVED && ws !== undefined}
  <a role="menuitem" href={`${base}/onboarding`} onclick={close}>{m.helpSetup()}</a>
{/if}
{#if hasPalette}
  <button
    role="menuitem"
    onclick={() => {
      close();
      search();
    }}
  >
    {m.commandsPlaceholder()}
  </button>
{/if}
<a role="menuitem" href="/THIRD-PARTY-NOTICES.txt" target="_blank" rel="noopener" onclick={close}>
  {m.helpNotices()}
</a>
