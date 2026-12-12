<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Empty: what will be here and the action that fills it; never a bare "No data". -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { IconName } from "#lib/ui/icons.ts";

  let {
    title,
    body,
    icon = "info",
    actions,
  }: { title: string; body: string; icon?: IconName; actions?: Snippet } = $props();
</script>

<div class="k-empty">
  <span class="ic"><Icon name={icon} /></span>
  <h3>{title}</h3>
  <p>{body}</p>
  {#if actions}<div class="acts">{@render actions()}</div>{/if}
</div>
