<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- One icon from the copied set (icons.ts); decorative unless `label` is given. -->
<script lang="ts">
  import { ICONS, type IconName } from "./icons";

  let { name, small = false, label }: { name: IconName; small?: boolean; label?: string } = $props();
</script>

<svg
  class={["i", small && "sm"]}
  viewBox="0 0 24 24"
  role={label ? "img" : undefined}
  aria-label={label}
  aria-hidden={label ? undefined : "true"}
  focusable="false"
>
  {#each ICONS[name] as [tag, attrs], i (i)}
    <svelte:element this={tag} {...attrs} />
  {/each}
</svg>
