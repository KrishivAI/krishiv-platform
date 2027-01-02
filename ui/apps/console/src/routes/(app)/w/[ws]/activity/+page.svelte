<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/w/{ws}/activity`: everything that happens in the workspace. A person who may see one kind of it goes to its own
     page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import Activity from "#lib/activity/Activity.svelte";
  import { activityPages, activityTabs } from "#lib/activity/tabs.ts";
  import { workspaceBase } from "#lib/frame/menu.ts";
  import { consolePath } from "#lib/nav.ts";
  import { capabilitiesQuery } from "#lib/session.ts";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const tabs = $derived(caps.data ? activityTabs(activityPages(caps.data.menu)) : []);
  const only = $derived(tabs.some((t) => t.id === "activity") ? undefined : tabs[0]);

  $effect(() => {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- consolePath (nav.ts) applies the base as resolve() does
    if (only) void goto(consolePath(workspaceBase(ws)) + only.path, { replace: true });
  });
</script>

{#if !only}<Activity {ws} tab="activity" />{/if}
