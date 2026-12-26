<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What stands in an object's place once it is dropped: where it went, and the ways on from here. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { addressOf } from "#lib/catalog/address.ts";
  import { nameParts } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { DropAnswer } from "./lineage.ts";

  let { ws, dropped }: { ws: string; dropped: DropAnswer } = $props();
</script>

<div class="k-callout" role="status" tabindex="-1" {@attach (node: HTMLElement) => node.focus()}>
  <Icon name="info" />
  <div>
    <strong>{m.droppedTitle({ name: dropped.full_name })}</strong>
    <p>{dropped.in_trash ? m.droppedTrash() : m.droppedGone()}</p>
    <p class="l-ways">
      {#if dropped.in_trash}
        <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__deleted" })}>{m.openDeleted()}</a>
      {/if}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- a schema's address, built by addressOf -->
      <a href={addressOf(ws, ...nameParts(dropped.full_name).slice(0, -1))}>{m.openSchema()}</a>
    </p>
  </div>
</div>

<style>
  .l-ways {
    display: flex;
    gap: var(--space-2);
  }
</style>
