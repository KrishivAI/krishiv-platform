<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New dashboard": a title, and the name made from it. It is saved empty and opens in the editor. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { boardCompute, onlyCompute, runsSql } from "#lib/computes/only.ts";
  import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
  import { savingTo } from "#lib/computes/saving.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import { samePerson } from "#lib/person.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { NAME } from "./check.ts";
  import { createDashboard } from "./edit-queries.ts";
  import { blankDocument, nameOf } from "./edit.ts";
  import { dashboardQuery, dashboardsKey } from "./queries.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let dialog = $state<HTMLDialogElement>();
  let title = $state("");
  /** The name as typed; null follows the title. */
  let typed = $state<string | null>(null);
  const name = $derived(typed ?? nameOf(title));
  const bad = $derived(name !== "" && !NAME.test(name));

  /** Counts the times the dialog opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  let idIn = savingTo();
  let same = samePerson();
  const create = createMutation(() => ({
    // `to` is the workspace of the click: another one may be open once the computes are read.
    mutationFn: async (o: {
      to: string;
      name: string;
      title: string;
      opened: number;
      idIn: typeof idIn;
      same: typeof same;
    }) => {
      // Without a compute the server runs a dashboard on the one named `default`, which may not be the one there is.
      const id = await o.idIn(o.to);
      const only = onlyCompute((await usableComputesNow(client, o.to, id)).filter(runsSql));
      const compute = only ? boardCompute(only.name) : null;
      await o.same();
      const made = await createDashboard(id, o.name, { ...blankDocument(o.title), ...(compute ? { compute } : {}) });
      return { made, at: await addressOf(o.to, id) };
    },
    onSuccess: async ({ made, at }, o) => {
      client.setQueryData(dashboardQuery(at, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: dashboardsKey(o.to), refetchType: "none" });
      if (o.to !== page.params.ws || o.opened !== opened) return;
      open = false;
      await goto(resolve("/(app)/w/[ws]/dashboards/[dashboard]/edit", { ws: at, dashboard: made.id }));
    },
  }));
  // Only while the name shown is the one refused.
  const taken = $derived(
    create.error instanceof ApiError && create.error.status === 409 && create.variables?.name === name,
  );

  $effect(() => {
    if (open && !dialog?.open) {
      opened += 1;
      title = "";
      typed = null;
      create.reset();
      idIn = savingTo();
      same = samePerson();
      void idIn(ws).catch(() => undefined); // The save asks again.
      dialog?.showModal();
    } else if (!open && dialog?.open) dialog.close();
  });
</script>

<dialog
  bind:this={dialog}
  class="k-dialog k-confirm"
  aria-labelledby="{uid}-h"
  oncancel={() => (open = false)}
  onclose={() => {
    if (!dialog?.open) open = false;
  }}
>
  <form
    method="dialog"
    onsubmit={(event) => {
      event.preventDefault();
      if (title.trim() && NAME.test(name) && !create.isPending)
        create.mutate({ to: ws, name, title: title.trim(), opened, idIn, same });
    }}
  >
    <header><h2 id="{uid}-h">{m.newDashboard()}</h2></header>
    <div class="body stack">
      <div class="k-field">
        <label class="k-label" for="{uid}-title">{e.titleLabel()}</label>
        <input class="k-input" id="{uid}-title" autocomplete="off" maxlength="200" bind:value={title} />
      </div>
      <div class="k-field" class:k-field--error={bad || taken}>
        <label class="k-label" for="{uid}-name">{e.nameLabel()}</label>
        <input
          class="k-input mono"
          id="{uid}-name"
          autocomplete="off"
          spellcheck="false"
          maxlength="64"
          aria-describedby="{uid}-name-help"
          aria-invalid={bad || taken}
          value={name}
          oninput={(event) => {
            typed = event.currentTarget.value;
            if (taken) create.reset();
          }}
        />
        <span class="help" id="{uid}-name-help">{e.nameHelp()}</span>
        {#if bad}<span class="k-field-msg" role="alert">{e.problemName()}</span>{/if}
        {#if taken}<span class="k-field-msg" role="alert">{e.nameTaken()}</span>{/if}
      </div>
      {#if create.isError && !taken}<ErrorState error={create.error} />{/if}
    </div>
    <footer>
      <button type="button" class="k-btn" onclick={() => (open = false)}>{e.cancel()}</button>
      <button class="k-btn k-btn--primary" disabled={!title.trim() || !NAME.test(name) || create.isPending}>
        {create.isPending ? e.creating() : e.create()}
      </button>
    </footer>
  </form>
</dialog>
