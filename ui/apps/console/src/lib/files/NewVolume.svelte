<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New volume": a name and the schema it goes in. The new volume then opens, or goes to `onmade`. The server decides who may create one
     and where; its refusal is shown in the window. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { refusal } from "#lib/catalog/fileActions.ts";
  import { catalogKeys } from "#lib/catalog/keys.ts";
  import { nameParts } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/newvolume.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { roomsQuery } from "./places.ts";

  let {
    ws,
    open = $bindable(),
    onmade,
  }: {
    ws: string;
    open: boolean;
    /** Takes the new volume in place of its page. */
    onmade?: ((volume: { id: string; full_name: string }) => void) | undefined;
  } = $props();

  const client = useQueryClient();
  let name = $state("");
  let picked = $state("");
  /** The form was sent with something missing: only then does an empty field say so. */
  let tried = $state(false);

  const list = createInfiniteQuery(() => roomsQuery(ws));
  // A person's own schema comes last: what is made there is for them alone.
  const rooms = $derived(
    (list.data?.pages ?? [])
      .flatMap((p) => p.rooms)
      .toSorted((a, b) => Number(a.personal) - Number(b.personal) || a.name.localeCompare(b.name)),
  );
  /** Where there is one schema only, there is nothing to choose. */
  const schema = $derived(picked || (rooms.length === 1 && !list.hasNextPage ? (rooms[0]?.id ?? "") : ""));

  /** The workspace it was asked for in: another may be open when the answer comes. */
  type Order = { to: string; schema: string; name: string; opened: number };
  /** Counts the times the window opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  const create = createMutation(() => ({
    mutationFn: async (o: Order) =>
      body(
        await api.POST("/api/v1/w/{ws}/schemas/{sch}/volumes", {
          params: { path: { ws: o.to, sch: o.schema } },
          body: { name: o.name },
        }),
      ),
    onSuccess: async (made, o) => {
      void client.invalidateQueries({ queryKey: catalogKeys.places(o.to) });
      void client.invalidateQueries({ queryKey: catalogKeys.objects(o.to, o.schema) });
      if (o.to !== page.params.ws || o.opened !== opened || !open) return;
      open = false;
      if (onmade) return onmade(made);
      const volume = nameParts(made.full_name).map(encodeURIComponent).join("/");
      await goto(resolve("/(app)/w/[ws]/files/[...volume]", { ws: o.to, volume }));
    },
  }));
  const refused = $derived(create.isError ? refusal(create.error) : undefined);
  /** The name is in use: said at the name, and only while the name and schema shown are the ones refused. */
  const conflict = $derived(create.error instanceof ApiError && create.error.status === 409);
  const taken = $derived(
    conflict && create.variables?.name === name.trim() && create.variables.schema === schema ? refused : undefined,
  );

  $effect(() => {
    if (!open) return;
    opened += 1;
    name = picked = "";
    tried = false;
    // Its state changes while it runs, and would start this again.
    untrack(() => create.reset());
  });

  function send() {
    tried = true;
    if (create.isPending || schema === "" || name.trim() === "") return;
    create.mutate({ to: ws, schema, name: name.trim(), opened });
  }
</script>

<FormDialog
  bind:open
  title={m.title()}
  action={create.isPending ? m.creating() : m.create()}
  busy={create.isPending}
  onsubmit={send}
>
  <Field label={m.nameLabel()} hint={m.nameHelp()} error={tried && name.trim() === "" ? m.nameRequired() : taken}>
    {#snippet control(at)}
      <input
        class="k-input"
        {...at}
        required
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        bind:value={name}
      />
    {/snippet}
  </Field>
  {#if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else}
    <Field
      label={m.schemaLabel()}
      hint={list.isSuccess && !list.hasNextPage && rooms.length === 0 ? m.schemaNone() : undefined}
      error={tried && schema === "" ? m.schemaRequired() : undefined}
    >
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} required value={schema} onchange={(e) => (picked = e.currentTarget.value)}>
            <option value="">{m.schemaChoose()}</option>
            {#each rooms as s (s.id)}<option value={s.id}>{s.name}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    <More {list} label={m.moreSchemas()} />
  {/if}
  {#snippet notice()}
    {#if refused && !conflict}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <p>{refused}</p>
      </div>
    {/if}
  {/snippet}
</FormDialog>
