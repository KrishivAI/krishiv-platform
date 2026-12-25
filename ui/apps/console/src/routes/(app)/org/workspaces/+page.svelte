<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's workspaces, `/org/workspaces`: name, state and when each was created, each linked to its page.
     This edition has the one workspace made at set-up, so the page offers no way to make or delete one. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/workspaces.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { stateTone, stateWord, WORKSPACE_EVENTS, workspacesQuery } from "#lib/org/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const list = createQuery(() => workspacesQuery());
  $effect(() => getLive()?.watch(WORKSPACE_EVENTS));
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <PageHead title={m.title()} lead={list.data ? m.lead({ count: list.data.length }) : undefined} />
  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if list.data.length === 0}
    <Empty heading={2} title={m.emptyTitle()} body={m.emptyBody()} icon="layers" />
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th scope="col">{m.colName()}</th>
            <th scope="col">{m.colState()}</th>
            <th scope="col">{m.colCreated()}</th>
          </tr>
        </thead>
        <tbody>
          {#each list.data as w (w.id)}
            <tr>
              <td class="lead" data-label={m.colName()}>
                <a href={resolve("/(app)/org/workspaces/[ws]", { ws: w.id })}>{w.name}</a>
              </td>
              <td data-label={m.colState()}><span class="k-badge {stateTone(w.state)}">{stateWord(w.state)}</span></td>
              <td data-label={m.colCreated()}>{date.format(Date.parse(w.created_at))}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>
