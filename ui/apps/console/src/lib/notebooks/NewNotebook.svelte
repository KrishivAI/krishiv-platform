<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New notebook": a name and the volume it goes in. The empty notebook then opens. The server decides who may write
     where; its refusal is shown in the window. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { pathWords, uploadWords } from "#lib/catalog/fileWords.ts";
  import { catalogKeys } from "#lib/catalog/keys.ts";
  import { lookupQuery } from "#lib/catalog/objects.ts";
  import { MY_FILES, placesOf, placesQuery } from "#lib/files/places.ts";
  import { filesMine } from "#lib/i18n/gen/filespage.ts";
  import * as m from "#lib/i18n/gen/newnotebook.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { createNotebook, nameTaken, notebookPath } from "./create.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const client = useQueryClient();
  let name = $state("");
  let picked = $state("");
  /** The form was sent with something missing: only then does an empty field say so. */
  let tried = $state(false);

  const list = createInfiniteQuery(() => placesQuery(ws));
  /** The person's own volume. Not every person has one, and one that cannot be read must not cost them the others. */
  const mine = createQuery(() => ({ ...lookupQuery(ws, MY_FILES, "volume"), retry: false }));
  const volumes = $derived(placesOf(list.data?.pages ?? [], mine.data?.items[0]));
  const none = $derived(list.isSuccess && !list.hasNextPage && !mine.isPending && volumes.length === 0);
  /** The person's own volume unless another is chosen; with one volume only, there is nothing to choose. */
  const only = $derived(
    volumes[0]?.mine || (volumes.length === 1 && list.isSuccess && !list.hasNextPage && !mine.isPending)
      ? volumes[0]?.id
      : undefined,
  );
  const volume = $derived(picked || (only ?? ""));
  const path = $derived(notebookPath(name));

  /** The workspace it was asked for in: another may be open when the answer comes. */
  type Order = { to: string; volume: string; path: string; opened: number };
  /** Counts the times the window opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  const create = createMutation(() => ({
    mutationFn: (o: Order) => createNotebook(o.to, o.volume, o.path),
    onSuccess: async (made, o) => {
      void client.invalidateQueries({ queryKey: catalogKeys.filesAll(o.to, o.volume) });
      if (o.to !== page.params.ws || o.opened !== opened || !open) return;
      open = false;
      await goto(resolve("/(app)/w/[ws]/notebooks/[file]", { ws: o.to, file: made.file_id }));
    },
  }));
  const refused = $derived(create.isError ? uploadWords(create.error) : undefined);
  /** The path is in use: said at the name, and only while the name and volume shown are the ones refused. */
  const conflict = $derived(nameTaken(create.error));
  const taken = $derived(
    conflict && create.variables?.path === path && create.variables?.volume === volume ? refused : undefined,
  );
  const nameError = $derived.by(() => {
    if (path === undefined) return tried ? m.nameRequired() : undefined;
    if (path.endsWith("/")) return tried ? m.nameEnd() : undefined;
    return pathWords(path) ?? taken;
  });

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
    if (create.isPending || volume === "" || path === undefined || path.endsWith("/") || pathWords(path)) return;
    create.mutate({ to: ws, volume, path, opened });
  }
</script>

<FormDialog
  bind:open
  title={m.title()}
  action={create.isPending ? m.creating() : m.create()}
  busy={create.isPending}
  onsubmit={send}
>
  <Field label={m.nameLabel()} help={m.nameHelp()} error={nameError}>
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
  {#if list.isError && !list.isFetchNextPageError && volumes.length === 0}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else}
    <Field
      label={m.volumeLabel()}
      help={m.volumeHelp()}
      hint={none ? m.volumeNone() : undefined}
      error={tried && volume === "" ? m.volumeRequired() : undefined}
    >
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} required value={volume} onchange={(e) => (picked = e.currentTarget.value)}>
            <option value="">{m.volumeChoose()}</option>
            {#each volumes as v (v.id)}<option value={v.id}>{v.mine ? filesMine() : v.full_name}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    <More {list} label={m.moreVolumes()} />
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
