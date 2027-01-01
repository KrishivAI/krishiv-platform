<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The editor of a dashboard, `/w/{ws}/dashboards/{dashboard}/edit`. A phone reads dashboards and does not edit
     them. -->
<script lang="ts">
  import "#lib/dashboards/dashboards.css";
  import "#lib/dashboards/edit.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import Editor from "#lib/dashboards/Editor.svelte";
  import { readDashboard } from "#lib/dashboards/document.ts";
  import { dashboardQuery } from "#lib/dashboards/queries.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { may } from "#lib/rights.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.dashboard ?? "");
  const object = createQuery(() => dashboardQuery(ws, id));
  const phone = new MediaQuery("(max-width: 767px)");
  const missing = $derived(object.error instanceof ApiError && object.error.status === 404);
  // An open editor holds what is not saved yet: it stays when the right ends, and the save says what the server said.
  let opened = $state("");
  const canEdit = $derived(opened === `${ws}/${id}` || (object.data !== undefined && may(object.data, "WRITE")));
  $effect(() => {
    if (canEdit) opened = `${ws}/${id}`;
  });
  // An editor once shown stays mounted, hidden, on a phone: narrowing the window does not drop what is not saved.
  let shown = $state("");
  $effect(() => {
    if (canEdit && !phone.current) shown = `${ws}/${id}`;
  });
  const title = $derived(object.data ? readDashboard(object.data.document).title || object.data.name : undefined);
</script>

{#snippet toList()}<a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards", { ws })}>{m.backToList()}</a>{/snippet}
{#snippet toRead()}
  <a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: id })}>{e.read()}</a>
{/snippet}

<svelte:head>
  <title>{title ? e.editTitle({ title }) : m.title()} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>
<div class="k-page k-page--full db-page">
  {#if object.isPending}
    <Loading lines={5} />
  {:else if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="dash" heading={1} actions={toList} />
  {:else if !object.data}
    <h1 class="sr-only">{m.title()}</h1>
    <ErrorState error={object.error} onRetry={() => object.refetch()} />
  {:else if !canEdit}
    <div class="k-page-head"><h1>{title ?? m.title()}</h1></div>
    <Empty title={e.readerTitle()} body={e.readerBody()} icon="lock" actions={toRead} />
  {:else}
    {#if phone.current}
      <div class="k-page-head"><h1>{title ? e.editTitle({ title }) : m.title()}</h1></div>
      <Empty title={e.narrowTitle()} body={e.narrowBody()} icon="dash" actions={toRead} />
    {/if}
    {#if shown === `${ws}/${id}`}
      <div class="de-kept" hidden={phone.current}>
        {#key `${ws}/${id}`}<Editor {ws} object={object.data} />{/key}
      </div>
    {/if}
  {/if}
</div>
