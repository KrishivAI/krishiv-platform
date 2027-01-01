<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New catalog": a name and, if wanted, a comment. The catalog belongs to who made it, and its page opens. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { catalogNameOk, nameTaken } from "./external.ts";
  import { catalogKeys } from "./keys.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let name = $state("");
  let comment = $state("");
  /** Sent with a name the server would not take. */
  let bad = $state(false);

  /** Counts the times the form opened: an answer to one that was closed and opened again does not close it. */
  let opened = 0;
  const create = createMutation(() => ({
    mutationFn: async (o: { name: string; comment: string; opened: number }) =>
      body(
        await api.POST("/api/v1/w/{ws}/catalogs", {
          params: { path: { ws } },
          body: { name: o.name, ...(o.comment ? { comment: o.comment } : {}) },
        }),
      ),
    onSuccess: async (made, o) => {
      void client.invalidateQueries({ queryKey: catalogKeys.catalogs(ws) });
      if (o.opened !== opened) return;
      open = false;
      await goto(resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: encodeURIComponent(made.name) }));
    },
  }));
  // Only while the name shown is the one refused.
  const taken = $derived(nameTaken(create.error) && create.variables?.name === name.trim());

  $effect(() => {
    if (!open) return;
    opened += 1;
    name = comment = "";
    bad = false;
    // Not when the answer comes: a refusal keeps the form as it is.
    untrack(() => create.reset());
  });

  function send() {
    bad = !catalogNameOk(name);
    if (!bad && !create.isPending) create.mutate({ name: name.trim(), comment: comment.trim(), opened });
  }
</script>

<FormDialog
  bind:open
  title={m.newCatalog()}
  action={create.isPending ? x.creating() : m.newCatalogCreate()}
  busy={create.isPending}
  onsubmit={send}
>
  <div class="k-field" class:k-field--error={bad || taken}>
    <label class="k-label" for="{uid}-name">{x.catalogName()}</label>
    <input
      class="k-input mono"
      id="{uid}-name"
      autocomplete="off"
      spellcheck="false"
      maxlength="255"
      aria-describedby="{uid}-help{bad || taken ? ` ${uid}-wrong` : ''}"
      aria-invalid={bad || taken}
      bind:value={name}
      oninput={() => (bad = false)}
    />
    <span class="help" id="{uid}-help">{x.catalogNameHelp()}</span>
    {#if bad || taken}
      <span class="k-field-msg" id="{uid}-wrong" role="alert">{bad ? x.needCatalog() : x.nameTaken()}</span>
    {/if}
  </div>
  <div class="k-field">
    <label class="k-label" for="{uid}-comment">{m.newCatalogComment()}</label>
    <input class="k-input" id="{uid}-comment" autocomplete="off" maxlength="4000" bind:value={comment} />
  </div>
  {#if create.isError && !taken}<ErrorState error={create.error} />{/if}
</FormDialog>
