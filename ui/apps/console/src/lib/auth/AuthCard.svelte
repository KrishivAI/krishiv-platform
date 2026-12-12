<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The card every page before sign-in uses (sign-in.html, setup.html, invite.html, device.html): the brand, one
     box with the page's content, and a line under it. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/auth.ts";

  let { children, foot }: { children: Snippet; foot?: Snippet } = $props();
</script>

<main class="auth" id="main" tabindex="-1">
  <div class="auth-card">
    <div class="brand">
      <svg class="k-mark" viewBox="-12 -12 714 609" aria-hidden="true">
        <path class="s" d="M0 0H212V50L0 262Z" /><path class="s" d="M0 420L420 0H620L35 585H0Z" /><path
          class="b"
          d="M298 432L425 305L688 568L671 585H451Z"
        />
      </svg>
      <b>{m.brand()}</b>
    </div>
    <div class="box">{@render children()}</div>
    {#if foot}<div class="auth-foot">{@render foot()}</div>{/if}
  </div>
</main>
