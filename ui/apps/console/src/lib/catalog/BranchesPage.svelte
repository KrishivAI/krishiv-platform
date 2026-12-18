<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspace's branches, `/w/{ws}/catalog/__branches`: those of all its tables and those of one. A table's
     own are on its page's Branches tab. The catch-all catalog route shows it: a route of its own adds to every
     page's first JavaScript. -->
<script lang="ts">
  import BranchesView from "./BranchesView.svelte";
  import * as b from "#lib/i18n/gen/branches.ts";

  let { ws }: { ws: string } = $props();
</script>

<div class="k-page">
  <div class="k-page-head"><h1>{b.title()}</h1></div>
  {#key ws}<BranchesView {ws} />{/key}
</div>
