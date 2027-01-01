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
  import * as home from "#lib/i18n/gen/home.ts";
  import { ONBOARDING_SERVED } from "#lib/onboarding-served.ts";
  import { type Onboarding, onboardingKey, onboardingQuery, wantsSetupPage } from "#lib/onboarding.ts";
  import { takeSetupRedirect } from "#lib/prefs.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { consolePath } from "#lib/nav.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";

  const ws = $derived(page.params.ws ?? "");

  const me = createQuery(() => meQuery());
  const caps = createQuery(() => capabilitiesQuery(ws));
  const mayQuery = $derived(caps.data?.create.includes("query") ?? false);
  const mayLoad = $derived(TABLE_LOADS_SERVED && (caps.data?.create.includes("table") ?? false));
  // The night belongs to the evening until 5. The hour is the person's own zone's.
  const greeting = $derived.by(() => {
    const name = me.data?.name.trim().split(/\s+/)[0];
    if (!name) return m.menuHome();
    const hour = Number.parseInt(
      new Intl.DateTimeFormat("en", { hour: "numeric", hourCycle: "h23", timeZone: timeZone() }).format(),
      10,
    );
    return hour >= 5 && hour < 12
      ? home.homeMorning({ name })
      : hour >= 12 && hour < 18
        ? home.homeAfternoon({ name })
        : home.homeEvening({ name });
  });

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
    <h1>{greeting}</h1>
    {#if mayQuery || mayLoad}
      <div class="actions">
        <!-- eslint-disable svelte/no-navigation-without-resolve -- consolePath() resolves it -->
        {#if mayLoad}
          <a class="k-btn" href={consolePath(`/w/${encodeURIComponent(ws)}/catalog/__new-table`)}>
            {home.homeLoadData()}
          </a>
        {/if}
        {#if mayQuery}
          <a class="k-btn k-btn--primary" href={consolePath(`/w/${encodeURIComponent(ws)}/sql`)}>
            <Icon name="code" small />
            {home.homeNewQuery()}
          </a>
        {/if}
        <!-- eslint-enable svelte/no-navigation-without-resolve -->
      </div>
    {/if}
  </div>
  <Lazy load={() => import("#lib/Home.svelte")}>
    {#snippet children(Home)}
      <Home {ws} />
    {/snippet}
  </Lazy>
</div>
