<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The frame of one row's details: the section beside the list, or on a phone a page of its own with the way back and
     its buttons above the menu. -->
<script lang="ts">
  import "./row-details.css";
  import type { Snippet } from "svelte";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  let {
    label,
    title = label,
    phone,
    list,
    back,
    close,
    actions,
    children,
  }: {
    /** What it is: "Query". */
    label: string;
    /** The heading on a phone, where that says more. */
    title?: string;
    phone: boolean;
    /** The address of the list. */
    list: string;
    /** What the way back is called: the list. */
    back: string;
    close: () => void;
    actions?: Snippet | undefined;
    children: Snippet;
  } = $props();

  showSection("right", () => (phone ? undefined : { label, body: section, onclose: close }));
</script>

{#snippet section()}
  {@render children()}
  {#if actions}<div class="rd-foot">{@render actions()}</div>{/if}
{/snippet}

{#if phone}
  <PageHead {title} back={{ href: list, label: back }} {actions} bar />
  {@render children()}
{/if}
