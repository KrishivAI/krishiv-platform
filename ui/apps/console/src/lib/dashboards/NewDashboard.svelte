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
  let held = new Map<string, Try>();
  let idIn = savingTo();
  let same = samePerson();
  // `to` is the workspace of the click: another one may be open once the computes are read.
  type Order = { to: string; title: string; opened: number; idIn: typeof idIn; same: typeof same };
  const make = async (id: string, o: Order) => {
    const tries = held;
    // Without a compute the server runs a dashboard on the one named `default`, which may not be the one there is.
    const only = onlyCompute((await usableComputesNow(client, o.to, id)).filter(runsSql));
    return createNamed(id, o.title, tries, only ? boardCompute(only.name) : null, o.same);
  };
  /** A creation begun here. The same title, sent again from the window opened anew, gets this one: `seen` is the opening
   * that was shown it, and one sent from a later opening is a new dashboard. `owed` says that it was made, but the one
   * who asked was told of an error: it is kept for the next try. */
  type Made = { title: string; board: ReturnType<typeof make>; owed: boolean; seen: number };
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- nothing on the page is drawn from it
  let begun = new Map<string, Made>();
  /** How many clicks are at work. Until the last one ends nothing is forgotten: it may be on its way to ask for it. */
  let working = 0;
  /** Counts the people: one more when somebody else signs in. */
  let person = 0;
  // What one person made, with their compute and key, is not the answer to the next one.
  const stop = onOtherPerson(() => {
    person += 1;
    held = new Map();
    begun = new Map();
  });
  /** The page was left: a creation that ends after that is not opened, and nobody is asked any more whose it is. */
  let left = false;
  onDestroy(() => {
    left = true;
    stop();
  });
  const create = createMutation(() => ({
    mutationFn: async (o: Order) => {
      const by = person;
      const stillThey = () => {
        if (person !== by) throw new Error("Another person is signed in.");
      };
      let one: Made | undefined;
      working += 1;
      try {
        // By the id: the name may be another workspace's when the window opens again.
        const id = await o.idIn(o.to);
        stillThey();
        const of = JSON.stringify([id, o.title]);
        const before = begun.get(of);
        const joined = before !== undefined && before.seen >= o.opened ? before : undefined;
        const mine = joined ?? { title: o.title, board: make(id, o), owed: false, seen: Infinity };
        begun.set(of, mine);
        const made = await mine.board.catch((error: unknown) => {
          if (begun.get(of) === mine) begun.delete(of);
          throw error;
        });
        one = mine;
        if (joined) await o.same();
        const at = await addressOf(o.to, id);
        // Last, with nothing to wait for after it: what follows puts the dashboard where the one signed in sees it.
        stillThey();
        if (o.opened === opened) {
          one.owed = false;
          one.seen = o.opened;
        }
        return { made, at };
      } catch (error) {
        if (one) one.owed = true;
        // Which workspace it is for was not learnt, so it may be any of this title that was not shown yet.
        else for (const b of begun.values()) if (b.title === o.title && b.seen === Infinity) b.owed = true;
        throw error;
      } finally {
        working -= 1;
        if (working === 0) for (const [of, { owed }] of begun) if (!owed) begun.delete(of);
      }
    },
    onSuccess: async ({ made, at }, o) => {
      void client.invalidateQueries({ queryKey: dashboardsKey(o.to), refetchType: "none" });
      if (left) return;
      client.setQueryData(dashboardQuery(at, made.id).queryKey, made);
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
