<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The person's own pages: the frame around every `/me` page, with the person's stream. -->
<script lang="ts">
  import AreaFrame from "#lib/frame/AreaFrame.svelte";

  let { children } = $props();
</script>

<AreaFrame area={{ kind: "me" }}>{@render children()}</AreaFrame>
