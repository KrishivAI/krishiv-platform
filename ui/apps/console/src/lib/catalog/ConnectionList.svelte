<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The connections at the end of the Data page. Loaded once there is one to list: the names of the connectors' kinds
     and fields come with it, which a workspace without connections does not need. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { addressOf, kindName } from "./connectors.ts";
  import type { Connection } from "./external.ts";

  let { ws, items }: { ws: string; items: Connection[] } = $props();
</script>

<ul class="k-list">
  {#each items as c (c.id)}
    <ListRow
      icon="db"
      name={c.name}
      line={[kindName(c.kind), addressOf(c), c.options.database].filter(Boolean).join(", ")}
      href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: c.id })}
    />
  {/each}
</ul>
