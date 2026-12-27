<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new connection of one kind: reads the connector's manifest, draws its form and creates the connection. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack, type Snippet } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/connectors.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ConnectionForm from "./ConnectionForm.svelte";
  import { createBody, initialValues } from "./connection-values.ts";
  import { manifestQuery, type Manifest, type Values } from "./connectors.ts";
  import type { Connection } from "./external.ts";
  import { catalogKeys as keys } from "./keys.ts";

  let {
    ws,
    kind,
    cancel,
    onmade,
  }: {
    ws: string;
    kind: string;
    cancel: Snippet;
    /** The connection exists: where to go next. */
    onmade: (id: string) => Promise<void>;
  } = $props();

  const client = useQueryClient();
  const manifest = createQuery(() => ({ ...manifestQuery(ws, kind), retry: false }));
  const missing = $derived(manifest.error instanceof ApiError && manifest.error.status === 404);

  let values = $state<Values>();
  $effect(() => {
    const read = manifest.data;
    if (read && !untrack(() => values)) values = initialValues(read);
  });

  const create = createMutation(() => ({
    mutationFn: async ({ of, typed }: { of: Manifest; typed: Values }) =>
      body(await api.POST("/api/v1/w/{ws}/connections", { params: { path: { ws } }, body: createBody(of, typed) })),
    onSuccess: async (made: Connection) => {
      client.setQueryData(keys.connection(ws, made.id), made);
      void client.invalidateQueries({ queryKey: keys.connections(ws) });
      await onmade(made.id);
    },
  }));
</script>

{#if missing}
  <Empty title={m.unknownKind()} body={m.pickNoneBody()} icon="db" />
{:else if manifest.isError}
  <ErrorState read error={manifest.error} onRetry={() => manifest.refetch()} />
{:else if !manifest.data || !values}
  <Loading lines={5} />
{:else}
  {@const of = manifest.data}
  <ConnectionForm
    manifest={of}
    bind:values
    busy={create.isPending}
    error={create.error}
    action={create.isPending ? x.creating() : x.create()}
    {cancel}
    onsubmit={async () => values && create.mutateAsync({ of, typed: $state.snapshot(values) })}
  />
{/if}
