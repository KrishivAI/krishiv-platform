<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity, Runs: the page's head. The list is `lib/activity/Runs.svelte`, loaded beside it. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { page } from "$app/state";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/activity.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const list = () => import("#lib/activity/Runs.svelte");
</script>

<svelte:head><title>{m.runsTitle()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <AreaHead {ws} entry="activity" current="runs" title={m.runsTitle()} lead={m.runsIntro()} />
  <Lazy load={list} loading={Loading}>
    {#snippet children(Runs)}
      <Runs {ws} />
    {/snippet}
  </Lazy>
</div>
