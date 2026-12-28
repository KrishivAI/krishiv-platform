<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Drop a connection, asked once. A connection that catalogs still read through is refused, and the dialog names
     those the caller can see. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/connectors.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { inUse } from "./connection-values.ts";
  import type { Connection } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";

  let { ws, connection, open = $bindable(false) }: { ws: string; connection: Connection; open?: boolean } = $props();

  const client = useQueryClient();
  const drop = createMutation(() => ({
    mutationFn: async (of: Connection) => {
      await api.DELETE("/api/v1/w/{ws}/connections/{con}", {
        params: { path: { ws, con: of.id }, header: ifMatch(of.version) },
      });
    },
    onSuccess: async (_: unknown, of: Connection) => {
      open = false;
      void client.invalidateQueries({ queryKey: keys.connections(ws) });
      await goto(resolve("/(app)/w/[ws]/catalog", { ws }));
      client.removeQueries({ queryKey: keys.connection(ws, of.id) });
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 412)
        void client.invalidateQueries({ queryKey: keys.connection(ws, connection.id) });
    },
  }));
  $effect(() => {
    if (!open) drop.reset();
  });
  const used = $derived(inUse(drop.error));
  const stale = $derived(drop.error instanceof ApiError && drop.error.status === 412);
</script>

<Confirm
  bind:open
  title={m.dropTitle({ name: connection.name })}
  action={m.drop()}
  danger
  busy={drop.isPending}
  onconfirm={() => drop.mutate(connection)}
>
  <p>{m.dropBody()}</p>
  {#if used}
    <p class="k-field-msg" role="alert">{used}</p>
  {:else if stale}
    <p class="k-field-msg" role="alert">{m.dropChanged()}</p>
  {:else if drop.isError}
    <ErrorState error={drop.error} title={m.dropFailed()} />
  {/if}
</Confirm>
