<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Projects, `/w/{ws}/projects`: what the caller's projects deployed, a row for each target they may use. A per-person
     target shows the caller's own deployment; an admin also sees how many people have one. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/projects.ts";
  import { projectsQuery } from "#lib/projects/queries.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const list = createInfiniteQuery(() => projectsQuery(ws));
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
</script>

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.crumbJobs()}</a>
    <span aria-hidden="true">/</span>
    <span>{m.title()}</span>
  </nav>
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro({ ws })}</p>
    </div>
  </div>

  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if shown.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="jobs" />
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colTarget()}</th>
            <th>{m.colDeployed()}</th>
            <th>{m.colOwner()}</th>
            <th class="c-opt">{m.colPeople()}</th>
          </tr>
        </thead>
        <tbody>
          {#each shown as t (`${t.project}/${t.target}`)}
            <tr>
              <td class="lead" data-label={m.colTarget()}>
                <a
                  class="jb-name"
                  href={resolve("/(app)/w/[ws]/projects/[project]/targets/[target]", {
                    ws,
                    project: t.project,
                    target: t.target,
                  })}
                >
                  {t.project} / {t.target}
                </a>
              </td>
              <td data-label={m.colDeployed()}>
                {#if t.current_deployment}
                  <span class="k-badge k-badge--ok">{m.deployed()}</span>
                {:else}
                  <span class="jb-quiet">{t.per_person ? m.notDeployedByYou() : m.notDeployed()}</span>
                {/if}
              </td>
              <td data-label={m.colOwner()}>
                {#if t.per_person}
                  {m.perPerson()}
                {:else if t.owner}
                  {t.owner.name}
                  {#if !t.owner.active}<span class="k-badge k-badge--warn">{m.personInactive()}</span>{/if}
                {:else}
                  {m.noValue()}
                {/if}
              </td>
              <td class="c-opt" data-label={m.colPeople()}>
                {t.people === null ? m.noValue() : m.peopleCount({ count: t.people })}
                {#if t.inactive_people}
                  <span class="k-badge k-badge--warn">{m.peopleInactive({ count: t.inactive_people })}</span>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      <div class="k-grid-foot">
        <span>{m.shownLine({ count: shown.length })}</span>
        {#if list.hasNextPage}
          <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={() => list.fetchNextPage()}>
            {m.showMore()}
          </button>
        {/if}
      </div>
    </div>
  {/if}
</div>
