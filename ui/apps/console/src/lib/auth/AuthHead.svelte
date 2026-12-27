<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The head of every page in an `AuthCard`: where a multi-page flow is ("Step 1 of 2: your account"), the page's one
     title, and what to know before going on. A rule of one field goes into that field's help, not here. -->
<script lang="ts">
  import type { Snippet } from "svelte";

  let { title, step, lead, children }: { title: string; step?: string; lead?: string; children?: Snippet } = $props();
</script>

<div>
  {#if step}<p class="auth-step">{step}</p>{/if}
  <h1>{title}</h1>
  {#if lead}<p class="muted">{lead}</p>{/if}
  {@render children?.()}
</div>
