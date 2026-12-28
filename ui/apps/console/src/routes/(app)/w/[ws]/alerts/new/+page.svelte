<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new alert on a saved query. Without the right to create alerts the page says so. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- Cancel leads to the address of a page of this console, as the router gave it */
  import "#lib/queries/queries.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import AlertForm, { type AlertSave } from "#lib/alerts/AlertForm.svelte";
  import { emptyAlert } from "#lib/alerts/form.ts";
  import NotScheduled from "#lib/alerts/NotScheduled.svelte";
  import { alertKey, alertsKey, createAlert } from "#lib/alerts/queries.ts";
  import { cameFrom } from "#lib/came-from.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/alerts.ts";
  import * as e from "#lib/i18n/gen/alerts-edit.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const caps = createQuery(() => capabilitiesQuery(ws));
  const allowed = $derived(caps.data?.create.includes("alert") ?? false);
  let values = $state(emptyAlert());
  const back = cameFrom(() => resolve("/(app)/w/[ws]/alerts", { ws }));

  const create = createMutation(() => ({
    mutationFn: (s: AlertSave) => createAlert(ws, s.name, s.doc, s.queryVersion),
    onSuccess: async (made) => {
      client.setQueryData(alertKey(ws, made.id), made);
      void client.invalidateQueries({ queryKey: [...alertsKey(ws), "list"] });
      await goto(resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: made.id }));
    },
  }));
</script>

<svelte:head><title>{m.newAlert()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/alerts", { ws })}>{m.title()}</a>
  </nav>
  <div class="k-page-head"><h1>{m.newAlert()}</h1></div>
  {#if caps.isSuccess && !allowed}
    <Empty title={m.newAlert()} body={m.noRightCreate()} icon="lock" />
  {:else}
    <div class="al-stack">
      <NotScheduled />
      <AlertForm {ws} bind:values busy={create.isPending} error={create.error} onsubmit={(s) => create.mutateAsync(s)}>
        {#snippet cancel()}
          <a class="k-btn" href={back.path}>{e.cancel()}</a>
        {/snippet}
      </AlertForm>
    </div>
  {/if}
</div>
