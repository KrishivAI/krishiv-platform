<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The "…" menu of a row or a page: every action but the one primary button, Delete last. It opens beside its button
     and is not cut by a table that scrolls.

       <MoreMenu name={row.name}>
         {#snippet items(close)}
           <button role="menuitem" class="danger" onclick={() => { close(); ask(row); }}>{m.delete()}</button>
         {/snippet}
       </MoreMenu> -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Icon from "./Icon.svelte";
  import { place } from "./place.ts";

  let {
    name,
    items,
  }: {
    /** What the actions are for, in the button's name: "More actions: dev". */
    name: string;
    /** Buttons and links with `role="menuitem"`. `close` closes the menu and gives the focus back to its button. */
    items: Snippet<[() => void]>;
  } = $props();
</script>

<Dropdown
  label={f.moreActions({ name })}
  buttonClass="k-btn k-btn--icon k-btn--ghost"
  place={(button, menu) => {
    menu.style.position = "fixed";
    menu.style.width = "";
    place(button, menu, menu.offsetWidth, true);
  }}
  {items}
>
  {#snippet button()}<Icon name="more" />{/snippet}
</Dropdown>
