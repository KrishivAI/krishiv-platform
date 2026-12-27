<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspace's branches, `/w/{ws}/catalog/__branches`: those of all its tables and those of one. A table's
     own are on its page's Branches tab. The catch-all catalog route shows it: a route of its own adds to every
     page's first JavaScript. -->
<script lang="ts">
  import BranchesView from "./BranchesView.svelte";
  import * as b from "#lib/i18n/gen/branches.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  let { ws }: { ws: string } = $props();
  let creating = $state(false);
</script>

<div class="k-page">
  <PageHead title={b.title()} lead={b.intro()}>
    {#snippet help()}
      <p>{b.rules()}</p>
      <p>{b.limits()}</p>
    {/snippet}
    {#snippet actions()}
      <button class="k-btn k-btn--primary" type="button" onclick={() => (creating = true)}>{b.newHeading()}</button>
    {/snippet}
  </PageHead>
  {#key ws}<BranchesView {ws} bind:creating />{/key}
</div>
