<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home of a workspace: the frame's landing page. A first run goes on to the setup page, once per sign-in. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
  import { type Onboarding, onboardingKey, onboardingQuery, wantsSetupPage } from "#lib/onboarding.ts";
  import { takeSetupRedirect } from "#lib/prefs.ts";
  import Lazy from "#lib/states/Lazy.svelte";

  const ws = $derived(page.params.ws ?? "");

  // No retry and no message: a server without the route, or a failed read, leaves the person on Home.
  const onboarding = createQuery(() => ({ ...onboardingQuery(ws), retry: false, enabled: ONBOARDING_SERVED }));
  const client = useQueryClient();
  $effect(() => {
    // The answer is read from the cache by this workspace's own key: right after a switch of workspace the query's
    // `data` may still be the last one's. `data` only says when to look again.
    const state = onboarding.data && client.getQueryData<Onboarding>(onboardingKey(ws));
    if (wantsSetupPage(state) && takeSetupRedirect(ws)) {
      void goto(resolve("/(app)/w/[ws]/onboarding", { ws }), { replaceState: true });
    }
  });
</script>

<svelte:head><title>{m.menuHome()} · {inWorkspace(page.params.ws)}{m.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <h1>{m.menuHome()}</h1>
  </div>
  <Lazy load={() => import("#lib/Home.svelte")}>
    {#snippet children(Home)}
      <Home {ws} />
    {/snippet}
  </Lazy>
</div>
