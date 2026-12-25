<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A workspace's trail with its read, as one part to load when it is opened (U5's budget). -->
<script lang="ts">
  import { workspacePage } from "./queries.ts";
  import Trail from "./Trail.svelte";

  let {
    ws,
    search,
    principal,
    onnavigate,
  }: { ws: string; search: string; principal: string; onnavigate: (search: string) => void } = $props();
</script>

<Trail scope={ws} read={workspacePage(ws)} {search} {principal} {onnavigate} />
