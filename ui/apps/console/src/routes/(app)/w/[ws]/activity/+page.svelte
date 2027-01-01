<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/w/{ws}/activity` opens the first tab of Activity the person may see. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { activityTabs } from "#lib/activity/tabs.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/activity.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const first = $derived(activityTabs(caps.data?.menu)[0]);

  $effect(() => {
    if (first === "queries") void goto(resolve("/(app)/w/[ws]/queries", { ws }), { replace: true });
    else if (first === "runs") void goto(resolve("/(app)/w/[ws]/runs", { ws }), { replace: true });
    else if (first === "alerts") void goto(resolve("/(app)/w/[ws]/alerts", { ws }), { replace: true });
    else if (first === "health") void goto(resolve("/(app)/w/[ws]/monitoring", { ws }), { replace: true });
  });
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{m.title()}</h1></div>
  {#if caps.data && !first}
    <Empty title={m.noneTitle()} body={m.noneBody()} icon="hist" />
  {:else if caps.isError && !caps.data}
    <ErrorState read error={caps.error} onRetry={() => void caps.refetch()} />
  {:else}
    <Loading lines={5} />
  {/if}
</div>
