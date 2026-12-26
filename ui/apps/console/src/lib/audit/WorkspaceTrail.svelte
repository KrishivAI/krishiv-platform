<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A workspace's trail with its read, as one part to load when it is opened (U5's budget). -->
<script lang="ts">
  import { workspacePage, workspaceRecord } from "./queries.ts";
  import Trail from "./Trail.svelte";

  let {
    ws,
    path,
    keep,
    principal,
  }: { ws: string; path: string; keep: Record<string, string>; principal: string } = $props();
</script>

<Trail scope={ws} read={workspacePage(ws)} readOne={workspaceRecord(ws)} {path} {keep} {principal} />
