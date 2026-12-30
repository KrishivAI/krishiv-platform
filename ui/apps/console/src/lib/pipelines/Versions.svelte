<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The versions of a pipeline, newest first; a row opens its files. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { versionsQuery } from "./queries.ts";
  import { principalText } from "./people.ts";
  import { sourceText, stateText, stateTone } from "./text.ts";

  let { ws, pipeline, me }: { ws: string; pipeline: string; me: string | undefined } = $props();

  const versions = createInfiniteQuery(() => versionsQuery(ws, pipeline));
  const rows = $derived(versions.data?.pages.flatMap((p) => p.items) ?? []);
  const now = Date.now();
</script>

{#if versions.isPending}
  <Loading lines={4} />
{:else if versions.isError && rows.length === 0}
  <ErrorState error={versions.error} onRetry={() => void versions.refetch()} />
{:else}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.versionsLabel()}>
    <table class="k-grid k-grid--cards">
      <thead>
        <tr>
          <th>{m.colNumber()}</th>
          <th>{m.colState()}</th>
          <th>{m.colSavedBy()}</th>
          <th>{m.colWhen()}</th>
          <th>{m.colSource()}</th>
        </tr>
      </thead>
      <tbody>
        {#each rows as v (v.number)}
          <tr>
            <td class="lead" data-label={m.colNumber()}>
              <a href="{resolve('/(app)/w/[ws]/pipelines/[pipeline]', { ws, pipeline })}?version={v.number}">
                {m.versionName({ number: String(v.number) })}
              </a>
            </td>
            <td data-label={m.colState()}><span class={badgeClass(stateTone(v.state))}>{stateText(v.state)}</span></td>
            <td data-label={m.colSavedBy()}>{principalText(v.created_by, me)}</td>
            <td data-label={m.colWhen()}>
              <time datetime={v.created_at}>{startedText(v.created_at, now, locale())}</time>
            </td>
            <td data-label={m.colSource()}>{sourceText(v.source)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  {#if versions.isFetchNextPageError}<ErrorState error={versions.error} />{/if}
  {#if versions.hasNextPage}
    <p>
      <button class="k-btn" disabled={versions.isFetchingNextPage} onclick={() => void versions.fetchNextPage()}>
        {m.loadMore()}
      </button>
    </p>
  {/if}
{/if}
