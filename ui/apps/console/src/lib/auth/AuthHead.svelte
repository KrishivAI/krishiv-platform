<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The head of a page in an `AuthCard`: its one title, and what to know before going on. A rule of one field goes to
     that field, not here. -->
<script lang="ts">
  import type { Snippet } from "svelte";

  let { title, lead, children }: { title: string; lead?: string | undefined; children?: Snippet } = $props();
</script>

<div class="auth-head">
  <h1>{title}</h1>
  {#if lead}<p>{lead}</p>{/if}
  {@render children?.()}
</div>
