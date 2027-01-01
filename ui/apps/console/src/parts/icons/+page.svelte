<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<script lang="ts">
  import Icon from "#lib/ui/Icon.svelte";
  import { ICONS, type IconName } from "#lib/ui/icons.ts";

  const names = Object.keys(ICONS) as IconName[];
</script>

<svelte:head><title>Icons</title></svelte:head>

<h1>Icons</h1>
<ul>
  {#each names as name (name)}
    <li><Icon {name} /> <Icon {name} small /> {name}</li>
  {/each}
</ul>
