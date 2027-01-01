<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Edit a connection, `/w/{ws}/catalog/__connections/{connection}/edit`: its name and options, for people who manage
     it. Only what changed is sent, with `If-Match` of the version read. A `412` reads the connection again and merges
     three ways: a field only someone else changed shows their value, a field both changed keeps what was typed, and
     the page names both. Secrets are replaced one at a time on the connection's page. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { changedKeys, keyLabel, mergeValues, patchBody, savedValues } from "#lib/catalog/connection-values.ts";
  import { canManage, manifestQuery, type Manifest, type Values } from "#lib/catalog/connectors.ts";
  import { connectionQuery, type Connection } from "#lib/catalog/external.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/connectors.ts";
  import * as c from "#lib/i18n/gen/explorer.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import * as t from "#lib/i18n/gen/states.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const form = () => import("#lib/catalog/ConnectionForm.svelte");

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.connection ?? "");
  const client = useQueryClient();
  const connection = createQuery(() => ({ ...connectionQuery(ws, id), retry: false, staleTime: 0 }));
  const kind = $derived(connection.data?.kind ?? "");
  const manifest = createQuery(() => ({ ...manifestQuery(ws, kind), enabled: kind !== "" }));
  const home = $derived(resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: id }));

  // The form starts from the connection as first read and keeps what is typed when a refresh comes. The page stays when
  // the address moves to another connection, and then starts again from that one.
  let values = $state<Values>();
  let base = $state.raw<Connection>();
  let conflict = $state.raw<{ both: string[]; taken: string[] }>();
  $effect(() => {
    const read = connection.data;
    const of = manifest.data;
    if (read && of && base?.id !== read.id) {
      base = read;
      values = savedValues(of, read);
      conflict = undefined;
      save.reset();
    }
  });

  const patch = async (of: Manifest, typed: Values, before: Connection) =>
    body(
      await api.PATCH("/api/v1/w/{ws}/connections/{con}", {
        params: { path: { ws, con: before.id }, header: ifMatch(before.version) },
        body: patchBody(of, savedValues(of, before), typed),
      }),
    );
  const save = createMutation(() => ({
    mutationFn: async ({ of, typed, before }: { of: Manifest; typed: Values; before: Connection }) => {
      conflict = undefined;
      const was = savedValues(of, before);
      if (changedKeys(was, typed).length === 0) return before;
      try {
        return await patch(of, typed, before);
      } catch (error) {
        if (!(error instanceof ApiError && error.status === 412)) throw error;
        const fresh = await connectionQuery(ws, before.id).queryFn();
        client.setQueryData(keys.connection(ws, fresh.id), fresh);
        if (fresh.id !== id) throw error;
        base = fresh;
        const now = savedValues(of, fresh);
        // Only a secret was replaced meanwhile: nothing on this form, so the same change goes again.
        if (changedKeys(was, now).length === 0) return await patch(of, typed, fresh);
        const merged = mergeValues(was, now, typed);
        values = merged.values;
        conflict = {
          both: merged.both.map((key) => keyLabel(of.kind, key)),
          taken: merged.taken.map((key) => keyLabel(of.kind, key)),
        };
        throw error;
      }
    },
    onSuccess: async (saved: Connection) => {
      client.setQueryData(keys.connection(ws, saved.id), saved);
      void client.invalidateQueries({ queryKey: keys.connections(ws) });
      if (saved.id !== id) return;
      await goto(resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: id }));
    },
  }));

  const missing = $derived(connection.error instanceof ApiError && connection.error.status === 404);
  const name = $derived(connection.data?.name);
  const title = $derived(missing ? m.missing() : name ? m.editTitle({ name }) : m.edit());
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{f.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    {title}
    crumbs={[
      { label: c.title(), href: resolve("/(app)/w/[ws]/catalog", { ws }) },
      ...(connection.data ? [{ label: connection.data.name, href: home }] : []),
    ]}
  />
  {#if missing}
    <Empty title={m.missing()} body={m.missingBody()} icon="db" />
  {:else if connection.isError && !connection.data}
    <ErrorState read error={connection.error} onRetry={() => connection.refetch()} />
  {:else if connection.data && !canManage(connection.data)}
    <Empty title={m.noManage()} body={m.noManageBody()} icon="lock" />
  {:else if manifest.isError}
    <ErrorState read error={manifest.error} onRetry={() => manifest.refetch()} />
  {:else if !manifest.data || !values || base?.id !== id}
    <Loading lines={5} />
  {:else}
    {@const of = manifest.data}
    {@const before = base}
    {#snippet changed()}
      <div class="k-callout k-callout--warn stack" role="alert">
        {#if conflict && conflict.both.length > 0}<p>{m.changedBoth({ fields: conflict.both.join(", ") })}</p>{/if}
        {#if conflict && conflict.taken.length > 0}<p>{m.changedTaken({ fields: conflict.taken.join(", ") })}</p>{/if}
        {#if conflict && conflict.both.length + conflict.taken.length === 0}<p>{m.changedNone()}</p>{/if}
      </div>
    {/snippet}
    <Lazy load={form} loading={Loading}>
      {#snippet children(ConnectionForm)}
        {#if values}
          <ConnectionForm
            manifest={of}
            bind:values
            busy={save.isPending}
            error={conflict ? null : save.error}
            notice={conflict ? changed : undefined}
            action={save.isPending ? m.saving() : m.save()}
            onsubmit={async () => values && save.mutateAsync({ of, typed: $state.snapshot(values), before })}
          >
            {#snippet cancel()}
              <a
                class="k-btn"
                href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: id })}
              >
                {t.cancel()}
              </a>
            {/snippet}
          </ConnectionForm>
        {/if}
      {/snippet}
    </Lazy>
  {/if}
</div>
