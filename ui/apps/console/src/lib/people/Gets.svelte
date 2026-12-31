<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What somebody gets by being given data: the thing itself, and what has to be opened for them to reach it. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/give.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { Level } from "#lib/share/levels.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { getsText, reachQuery, type Target } from "./give.ts";

  let {
    ws,
    target,
    level,
    grantee,
    days = 0,
  }: {
    ws: string;
    target: Target;
    level: Level;
    /** Who gets it; without one, somebody new. */
    grantee?: string | undefined;
    /** For how long it is given; 0 is without an end. */
    days?: number;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const reach = createQuery(() => reachQuery(client, ws, target, grantee, days));
  const gets = $derived(getsText(target, level));
  const names = (parents: readonly { name: string }[]) =>
    new Intl.ListFormat(locale()).format(parents.map((p) => p.name));
</script>

<div class="k-field">
  <span class="k-label" id="{id}-h">{m.gets()}</span>
  <ul class="k-list gets" aria-labelledby="{id}-h">
    <ListRow icon="check" name={gets.text} line={gets.line} />
    {#if reach.data && reach.data.open.length > 0}
      <ListRow icon="check" name={m.getOpen({ names: names(reach.data.open) })} line={m.toReach()} />
    {/if}
    {#if reach.data && reach.data.closed.length > 0}
      <ListRow
        icon="warn"
        tone="warn"
        name={m.notOpened({ names: names(reach.data.closed) })}
        line={m.notOpenedLine()}
      />
    {/if}
  </ul>
</div>

<style>
  .gets :global(.line),
  .gets :global(.name) {
    white-space: normal;
    overflow-wrap: anywhere;
  }
</style>
