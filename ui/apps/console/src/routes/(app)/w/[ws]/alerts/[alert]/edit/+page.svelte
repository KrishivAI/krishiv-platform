<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An alert's settings. The form keeps what the person typed when somebody else saved first, and says so. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import AlertForm, { type AlertSave } from "#lib/alerts/AlertForm.svelte";
  import { readAlert, type AlertObject } from "#lib/alerts/document.ts";
  import { valuesOf, type AlertValues } from "#lib/alerts/form.ts";
  import NotScheduled from "#lib/alerts/NotScheduled.svelte";
  import { alertKey, alertQuery, alertsKey, saveAlert } from "#lib/alerts/queries.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/alerts.ts";
  import * as e from "#lib/i18n/gen/alerts-edit.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.alert ?? "");
  const client = useQueryClient();
  const alert = createQuery(() => ({ ...alertQuery(ws, id), staleTime: 0 }));

  let base = $state.raw<AlertObject | undefined>();
  let values = $state<AlertValues | undefined>();
  let conflict = $state<number | undefined>();
  $effect(() => {
    // Only an answer read for this page: a cached one may be older than the version the person is about to change.
    // A form once open stays when the right ends: the save says what the server said.
    if (alert.data && !alert.isFetching && !base && may(alert.data, "WRITE")) {
      base = alert.data;
      values = valuesOf(alert.data.name, alert.data.document);
    }
  });
  const title = $derived(base ? readAlert(base.document).title || base.name : "");

  const save = createMutation(() => ({
    mutationFn: async (s: AlertSave & { at: AlertObject }) => {
      conflict = undefined;
      try {
        return await saveAlert(ws, s.at, { doc: s.doc, queryVersion: s.queryVersion, note: s.note });
      } catch (err) {
        if (err instanceof ApiError && err.status === 412) {
          const fresh = await alertQuery(ws, id).queryFn();
          client.setQueryData(alertKey(ws, id), fresh);
          base = fresh;
          conflict = fresh.version;
        }
        throw err;
      }
    },
    onSuccess: async (saved) => {
      client.setQueryData(alertKey(ws, id), saved);
      void client.invalidateQueries({ queryKey: [...alertsKey(ws), "list"] });
      await goto(resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id }));
    },
  }));
  const reader = $derived(alert.data !== undefined && !alert.isFetching && !base && !may(alert.data, "WRITE"));
  const missing = $derived(alert.error instanceof ApiError && alert.error.status === 404);
</script>

{#snippet toRead()}
  <a class="k-btn" href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id })}>{e.read()}</a>
{/snippet}

<svelte:head><title>{title || m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="k-crumbs" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/alerts", { ws })}>{m.title()}</a>
    {#if base}
      <a href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id })}>{title}</a>
    {/if}
  </nav>
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search" />
  {:else if alert.isError && !base}
    <ErrorState read error={alert.error} onRetry={() => alert.refetch()} />
  {:else if reader}
    <Empty title={e.readerTitle()} body={e.readerBody()} icon="lock" actions={toRead} />
  {:else if !values || !base}
    <Loading lines={6} />
  {:else}
    {@const at = base}
    <div class="k-page-head"><h1>{e.editTitle({ title })}</h1></div>
    <div class="al-stack">
      <NotScheduled />
      {#if conflict !== undefined}
        <p class="k-callout k-callout--warn" role="alert">{e.staleBody({ version: conflict })}</p>
      {/if}
      <AlertForm
        {ws}
        bind:values
        saved={{
          document: at.document,
          query: readAlert(at.document).query,
          queryVersion: at.saved_query_version,
        }}
        busy={save.isPending}
        error={conflict === undefined ? save.error : null}
        onsubmit={(s) => save.mutateAsync({ ...s, at })}
      >
        {#snippet cancel()}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: id })}>{e.cancel()}</a>
        {/snippet}
      </AlertForm>
    </div>
  {/if}
</div>
