<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspace's branches, `/w/{ws}/catalog/__branches`: those of all its tables and those of one. A table's
     own are on its page's Branches tab. -->
<script lang="ts">
  import { page } from "$app/state";
  import BranchesView from "#lib/catalog/BranchesView.svelte";
  import * as b from "#lib/i18n/gen/branches.ts";
  import * as f from "#lib/i18n/gen/frame.ts";

  const ws = $derived(page.params.ws ?? "");
</script>

<svelte:head><title>{b.title()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{b.title()}</h1></div>
  {#key ws}<BranchesView {ws} />{/key}
</div>
