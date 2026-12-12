<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The organization area: the frame around every `/org` page, with the organization's stream ( section 2,
     page map section 4). Who sees which menu is the frame's; each page answers a `403` with "no access". -->
<script lang="ts">
  import AreaFrame from "#lib/frame/AreaFrame.svelte";

  let { children } = $props();
</script>

<AreaFrame area={{ kind: "org" }}>{@render children()}</AreaFrame>
