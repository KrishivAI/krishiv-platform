<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Rename and Drop for a table or a view, each with the views that fail after it. Drop goes with the version the page
     showed: a 412 reads the object again. The server decides who may do either. With `ask` they are opened from the page's
     own menu and there are no buttons here. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import { addressOf } from "#lib/catalog/address.ts";
  import { nameParts, type ObjectItem } from "#lib/catalog/objects.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FailingViews from "./FailingViews.svelte";
  import { type DropAnswer, dropObject, isTable, keptDaysQuery, nodeKey, renameObject } from "./lineage.ts";

  type What = "rename" | "drop";
  let {
    ws,
    o,
    ask,
    ondropped,
  }: {
    ws: string;
    o: ObjectItem;
    /** What the page's menu asked for; a new object each time. */
    ask?: { what: What };
    ondropped: (answer: DropAnswer) => void;
  } = $props();

  const client = useQueryClient();
  const id = $props.id();
  let renaming = $state(false);
  let dropping = $state(false);
  let busy = $state(false);
  let name = $state("");
  let failed = $state<unknown>();

  const status = $derived(failed instanceof ApiError ? failed.status : undefined);
  const dropTitle = $derived(status === 412 ? m.dropChanged() : status === 403 ? m.dropForbidden() : m.dropFailed());
  const renameTitle = $derived(
    status === 409
      ? m.nameTaken()
      : status === 400
        ? m.nameBad()
        : status === 403
          ? m.renameForbidden()
          : m.renameFailed(),
  );

  const table = $derived(isTable(o.kind));
  // An external table is deleted at once; everything else here goes to Recently deleted.
  const forGood = $derived(o.details?.managed === false);
  const days = createQuery(() => ({ ...keptDaysQuery(ws), enabled: dropping && !forGood, retry: false }));
  const kept = $derived.by(() => {
    if (forGood) return m.dropForGood();
    if (days.isPending) return "";
    if (days.data === undefined) return m.dropKeptAWhile();
    const day = new Intl.DateTimeFormat(locale(), { day: "numeric", month: "long", timeZone: timeZone() });
    const date = day.format(Date.now() + days.data * 86_400_000);
    return table ? m.dropKeptTable({ date }) : m.dropKeptView({ date });
  });

  function open(which: What) {
    failed = undefined;
    name = o.name;
    if (which === "rename") renaming = true;
    else dropping = true;
  }

  $effect(() => {
    const what = ask?.what;
    if (what) untrack(() => open(what));
  });

  // Set once the page of this object was left: a late answer then changes what is cached, not where the user is.
  let gone = false;
  onDestroy(() => (gone = true));

  async function rename() {
    const to = name.trim();
    if (to === "" || to === o.name) return;
    busy = true;
    failed = undefined;
    try {
      const next = await renameObject(ws, o.id, to);
      renaming = false;
      client.setQueryData(keys.object(ws, o.id), next);
      // The old name is not looked up again before the page has left it.
      const objects = { queryKey: ["w", ws, "object"] };
      await client.invalidateQueries({ ...objects, refetchType: "none" });
      const address = addressOf(ws, ...nameParts(next.full_name));
      // Whoever went on to another page meanwhile stays there.
      if (gone) return;
      // The rename is done whatever happens to the page: a navigation that fails loads the new address whole.
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- an object page's address, built by addressOf
      await goto(address, { replaceState: true }).catch(() => location.replace(address));
      void client.invalidateQueries(objects);
    } catch (e) {
      failed = e;
    } finally {
      busy = false;
    }
  }

  async function drop() {
    busy = true;
    failed = undefined;
    try {
      const answer = await dropObject(ws, o);
      dropping = false;
      ondropped(answer);
    } catch (e) {
      failed = e;
      if (e instanceof ApiError && e.status === 412) {
        void client.invalidateQueries({ queryKey: keys.object(ws, o.id) });
      }
    } finally {
      busy = false;
    }
  }
</script>

{#if !ask}
  <div class="a-row">
    <button class="k-btn k-btn--sm" type="button" onclick={() => open("rename")}>{m.rename()}</button>
    <button class="k-btn k-btn--sm" type="button" onclick={() => open("drop")}>{m.drop()}</button>
  </div>
{/if}

<Confirm
  bind:open={renaming}
  title={m.renameTitle({ name: o.name })}
  action={m.rename()}
  busy={busy || name.trim() === "" || name.trim() === o.name}
  onconfirm={rename}
>
  <div class="k-field">
    <label for="{id}-name">{m.newName()}</label>
    <input id="{id}-name" class="k-input mono" bind:value={name} autocomplete="off" spellcheck="false" />
  </div>
  {#if renaming}<FailingViews {ws} node={nodeKey(o)} of={o.full_name} {table} intro={m.renameViews()} />{/if}
  {#if failed}<ErrorState error={failed} title={renameTitle} />{/if}
</Confirm>

<Confirm bind:open={dropping} title={m.dropTitle({ name: o.name })} action={m.drop()} danger {busy} onconfirm={drop}>
  {#if kept}<p>{kept}</p>{/if}
  {#if dropping}<FailingViews {ws} node={nodeKey(o)} of={o.full_name} {table} intro={m.dropViews()} />{/if}
  {#if failed}<ErrorState error={failed} title={dropTitle} />{/if}
</Confirm>

<style>
  .a-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
</style>
