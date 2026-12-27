<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The person's own pages: the frame around every `/me` page, with the person's stream and the way
     back to the workspace. -->
<script lang="ts">
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import BackLink from "#lib/frame/BackLink.svelte";

  let { children } = $props();
</script>

<AreaFrame area={{ kind: "me" }}>
  {#snippet back()}<BackLink />{/snippet}
  {@render children()}
</AreaFrame>
