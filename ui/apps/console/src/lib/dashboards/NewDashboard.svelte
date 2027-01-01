<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New dashboard": its name is all that is asked. It is saved empty and opens ready to be arranged. -->
<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
  import { boardCompute, onlyCompute, runsSql } from "#lib/computes/only.ts";
  import { savingTo } from "#lib/computes/saving.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import { onOtherPerson, samePerson } from "#lib/person.ts";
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
  const make = async (id: string, o: Order) => {
    // Without a compute the server runs a dashboard on the one named `default`, which may not be the one there is.
    const only = onlyCompute((await usableComputesNow(client, o.to, id)).filter(runsSql));
    return createNamed(id, o.title, held, only ? boardCompute(only.name) : null, o.same);
  };
  /** A creation that no window has opened yet. The same title, sent again from the window opened anew, gets this one:
   * `waiting` counts those who ask for it, `owed` says that one of them failed after it was made. */
  type Made = { board: ReturnType<typeof make>; waiting: number; owed: boolean };
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- nothing on the page is drawn from it
  const running = new Map<string, Made>();
  // What one person made is not the answer to the next one.
  onDestroy(onOtherPerson(() => running.clear()));
  const create = createMutation(() => ({
    mutationFn: async (o: Order) => {
      // By the id: the name may be another workspace's when the window opens again.
      const id = await o.idIn(o.to);
      const of = JSON.stringify([id, o.title]);
      const joined = running.get(of);
      const one = joined ?? { board: make(id, o), waiting: 0, owed: false };
      running.set(of, one);
      one.waiting += 1;
      const forget = () => void (running.get(of) === one && running.delete(of));
      try {
        const made = await one.board.catch((error: unknown) => {
          forget();
          throw error;
        });
        if (joined) await o.same();
        if (running.get(of) !== one) throw new Error("Another person is signed in.");
        const at = await addressOf(o.to, id);
        if (o.opened === opened) one.owed = false;
        return { made, at };
      } catch (error) {
        one.owed = true;
        throw error;
      } finally {
        one.waiting -= 1;
        if (one.waiting === 0 && !one.owed) forget();
      }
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
