<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Home of a workspace: the frame's landing page. Its content (first-run panel, recent work) is UI1-11 (UI-G). On a
     first run (setup steps left, the page not hidden) it opens "Set up with your agent" once per tab (AO1-7); a
     server without the onboarding route leaves Home as it is. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { onboardingQuery, wantsSetupPage } from "#lib/onboarding.ts";
  import { takeSetupRedirect } from "#lib/prefs.ts";
  import Empty from "#lib/states/Empty.svelte";

  const ws = $derived(page.params.ws ?? "");
  const onboarding = createQuery(() => ({ ...onboardingQuery(ws), retry: false }));

  $effect(() => {
    if (wantsSetupPage(onboarding.data) && takeSetupRedirect(ws))
      void goto(resolve("/(app)/w/[ws]/onboarding", { ws }), { replaceState: true });
  });
</script>

<svelte:head><title>{m.menuHome()} · {page.params.ws} · {m.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{m.menuHome()}</h1></div>
  <Empty title={m.homeEmptyTitle()} body={m.homeEmptyBody()} icon="home" />
</div>
