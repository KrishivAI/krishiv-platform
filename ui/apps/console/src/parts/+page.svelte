<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The list of examples: every folder beside this file. To add a part, add `<part>/+page.svelte`. -->
<script lang="ts">
  const parts = Object.keys(import.meta.glob("./*/+page.svelte")).map((path) => path.split("/")[1]);
</script>

<svelte:head><title>Shared parts</title></svelte:head>

<h1>Shared parts</h1>
<ul>
  {#each parts as part (part)}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the test build stands at the root -->
    <li><a href="/{part}">{part}</a></li>
  {/each}
</ul>

<style>
  /* Links one under the other: each at least 24 px high, so a finger meets the right one. */
  a {
    display: inline-block;
    padding-block: 4px;
  }
</style>
