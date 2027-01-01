<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New dashboard": its name is all that is asked. It is saved empty and opens ready to be arranged. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
  import { boardCompute, onlyCompute, runsSql } from "#lib/computes/only.ts";
  import { savingTo } from "#lib/computes/saving.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import { samePerson } from "#lib/person.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { createNamed, type Try } from "./edit-queries.ts";
  import { dashboardQuery, dashboardsKey } from "./queries.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let title = $state("");
  let sent = $state(false);
  const missing = $derived(sent && title.trim() === "");

  /** Counts the times the dialog opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  /** The tries without an answer: they outlive the window, which may be closed and opened again. */
  const held = new Map<string, Try>();
  let idIn = savingTo();
  let same = samePerson();
  // `to` is the workspace of the click: another one may be open once the computes are read.
  type Order = { to: string; title: string; opened: number; idIn: typeof idIn; same: typeof same };
  const make = async (o: Order) => {
    // Without a compute the server runs a dashboard on the one named `default`, which may not be the one there is.
    const id = await o.idIn(o.to);
    const only = onlyCompute((await usableComputesNow(client, o.to, id)).filter(runsSql));
    const made = await createNamed(id, o.title, held, only ? boardCompute(only.name) : null, o.same);
    return { made, at: await addressOf(o.to, id) };
  };
  /** The creations that still run: the same title, sent again from the window opened anew, waits for its first one. */
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- nothing on the page is drawn from it
  const running = new Map<string, ReturnType<typeof make>>();
  const create = createMutation(() => ({
    mutationFn: async (o: Order) => {
      const of = JSON.stringify([o.to, o.title]);
      const first = running.get(of);
      if (first) {
        const done = await first;
        await o.same();
        return done;
      }
      const mine = make(o).finally(() => running.delete(of));
      running.set(of, mine);
      return mine;
    },
    onSuccess: async ({ made, at }, o) => {
      client.setQueryData(dashboardQuery(at, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: dashboardsKey(o.to), refetchType: "none" });
      if (o.to !== page.params.ws || o.opened !== opened) return;
      open = false;
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with the page's own parameter
      await goto(resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws: at, dashboard: made.id }) + "?change=1");
    },
  }));

  $effect(() => {
    if (!open) return;
    // Only opening starts afresh, not the creation's own progress.
    untrack(() => {
      opened += 1;
      title = "";
      sent = false;
      create.reset();
      idIn = savingTo();
      same = samePerson();
      void idIn(ws).catch(() => undefined); // The save asks again.
    });
  });
</script>

<FormDialog
  bind:open
  title={m.newDashboard()}
  action={create.isPending ? e.creating() : e.create()}
  busy={create.isPending}
  onsubmit={() => {
    sent = true;
    if (title.trim()) create.mutate({ to: ws, title: title.trim(), opened, idIn, same });
  }}
>
  <div class="k-field" class:k-field--error={missing}>
    <label class="k-label" for="{uid}-name">{e.nameLabel()}</label>
    <input
      class="k-input"
      id="{uid}-name"
      autocomplete="off"
      maxlength="200"
      placeholder={e.namePlaceholder()}
      aria-invalid={missing}
      bind:value={title}
    />
    {#if missing}<span class="k-field-msg" role="alert">{e.needName()}</span>{/if}
  </div>
  {#if create.isError}<ErrorState error={create.error} />{/if}
</FormDialog>
