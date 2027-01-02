<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a change of a tag would block, in the dialog that makes the change. Every view is counted; only those the
     person may see are named. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/tags-affected.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import type { AffectedViews } from "./affected.ts";

  let { would }: { would: AffectedViews } = $props();
</script>

{#snippet names(label: string, tables: AffectedViews["views"], count: number)}
  <div>
    <strong>{label}</strong>
    <ul class="k-list" aria-label={label}>
      {#each tables as t (t.table)}<ListRow name={t.name} />{/each}
      {#if count > tables.length}<ListRow name={m.unlisted({ count: count - tables.length })} />{/if}
    </ul>
  </div>
{/snippet}

<!-- It comes in answer to the form's button, below fields that can fill the screen. -->
<div class="stack" role="alert" {@attach (node) => node.scrollIntoView({ block: "nearest" })}>
  {#if would.count > 0}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <p>
        {m.blocked({ count: would.count })}
        {m.credentials({ minutes: Math.ceil(would.credentials_valid_seconds / 60) })}
      </p>
    </div>
    {@render names(m.blockedList(), would.views, would.count)}
  {/if}
  {#if would.uncovered_count > 0}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <p>{m.uncovered({ count: would.uncovered_count })}</p>
    </div>
    {@render names(m.uncoveredList(), would.uncovered, would.uncovered_count)}
  {/if}
</div>
