<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of Activity: one heading, the page's one button and the tabs Queries, Runs, Alerts and Health. The tabs are
     links, so each has an address, opens in a new browser tab and works with Back. The head never waits for data. -->
<script lang="ts">
  import "./activity.css";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/activity.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { activityTabs, type ActivityTab } from "./tabs.ts";

  interface Props {
    ws: string;
    tab: ActivityTab;
    /** The page's one button, only for a person who may use it. */
    action?: Snippet;
    children: Snippet;
  }
  const { ws, tab, action, children }: Props = $props();

  const caps = createQuery(() => capabilitiesQuery(ws));
  const tabs = $derived(activityTabs(caps.data?.menu, tab));
  const NAMES: Record<ActivityTab, () => string> = {
    queries: m.tabQueries,
    runs: m.tabRuns,
    alerts: m.tabAlerts,
    health: m.tabHealth,
  };
  const href = (t: ActivityTab): string => {
    if (t === "runs") return resolve("/(app)/w/[ws]/runs", { ws });
    if (t === "alerts") return resolve("/(app)/w/[ws]/alerts", { ws });
    if (t === "health") return resolve("/(app)/w/[ws]/monitoring", { ws });
    return resolve("/(app)/w/[ws]/queries", { ws });
  };
</script>

<svelte:head><title>{NAMES[tab]()} · {m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <h1>{m.title()}</h1>
    {#if action}<div class="actions">{@render action()}</div>{/if}
  </div>
  <nav class="k-tabs ac-tabs" aria-label={m.tabsLabel()}>
    {#each tabs as t (t)}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `href` resolves it -->
      <a class="k-tab" href={href(t)} aria-current={t === tab ? "page" : undefined}>{NAMES[t]()}</a>
    {/each}
  </nav>
  {@render children()}
</div>
