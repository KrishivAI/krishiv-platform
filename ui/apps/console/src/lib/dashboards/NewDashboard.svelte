<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New dashboard": its name is all that is asked. It is saved empty and opens ready to be arranged. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { createNamed } from "./edit-queries.ts";
  import { dashboardQuery, dashboardsKey } from "./queries.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let title = $state("");
  let sent = $state(false);
  const missing = $derived(sent && title.trim() === "");

  /** Counts the times the dialog opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  /** The keys of tries without an answer: they outlive the window, which may be closed and opened again. */
  const held = new Map<string, string>();
  const create = createMutation(() => ({
    mutationFn: (o: { title: string; opened: number }) => createNamed(ws, o.title, held),
    onSuccess: async (made, o) => {
      client.setQueryData(dashboardQuery(ws, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: dashboardsKey(ws), refetchType: "none" });
      if (o.opened !== opened) return;
      open = false;
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with the page's own parameter
      await goto(resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: made.id }) + "?change=1");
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
    if (title.trim()) create.mutate({ title: title.trim(), opened });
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
