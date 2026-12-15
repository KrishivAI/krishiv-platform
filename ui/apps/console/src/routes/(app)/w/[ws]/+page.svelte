<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Home of a workspace: the frame's landing page. Its content (first-run panel, recent work) is UI1-11 (UI-G). On a
     first run (setup steps left, the page not hidden) it opens "Set up with your agent" once per tab (AO1-7). On a
     server without the onboarding route (0.1) Home offers the sample data itself, the console's one way to it. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import * as ob from "#lib/i18n/gen/onboarding.ts";
  import { consolePath } from "#lib/nav.ts";
  import { onboardingQuery, wantsSetupPage } from "#lib/onboarding.ts";
  import { takeSetupRedirect } from "#lib/prefs.ts";
  import SampleData from "#lib/SampleData.svelte";
  import Empty from "#lib/states/Empty.svelte";

  const ws = $derived(page.params.ws ?? "");
  const onboarding = createQuery(() => ({ ...onboardingQuery(ws), retry: false }));
  const absent = $derived(onboarding.error instanceof ApiError && [404, 405].includes(onboarding.error.status));

  $effect(() => {
    if (wantsSetupPage(onboarding.data) && takeSetupRedirect(ws))
      void goto(resolve("/(app)/w/[ws]/onboarding", { ws }), { replaceState: true });
  });
</script>

<svelte:head><title>{m.menuHome()} · {page.params.ws} · {m.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{m.menuHome()}</h1></div>
  {#if absent}
    <section class="k-card stack" aria-label={ob.sampleLoad()}>
      <p>{ob.notAvailable()}</p>
      <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} />
    </section>
  {:else}
    <Empty title={m.homeEmptyTitle()} body={m.homeEmptyBody()} icon="home" />
  {/if}
</div>
