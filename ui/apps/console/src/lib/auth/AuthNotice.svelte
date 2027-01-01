<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What went wrong, or what to know first, on a page in an `AuthCard`: an icon, a title and one line. An error and a
     warning that stops the person are alerts; a note about how they came here is a `status`. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    tone = "err",
    title,
    line,
    role = "alert",
    children,
  }: {
    tone?: "err" | "warn";
    title: string;
    line?: string | undefined;
    role?: "alert" | "status";
    /** Under the line: a support id, a button. */
    children?: Snippet;
  } = $props();
</script>

<div class={["auth-notice", tone]} {role}>
  <Icon name={tone} />
  <div>
    <strong>{title}</strong>
    {#if line}<p>{line}</p>{/if}
    {@render children?.()}
  </div>
</div>
