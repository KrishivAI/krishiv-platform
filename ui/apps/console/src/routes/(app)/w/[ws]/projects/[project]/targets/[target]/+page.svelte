<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A target of a project, `/w/{ws}/projects/{project}/targets/{target}`: what is deployed, whose it is, and the
     deployments, newest first. On a per-person target it is the caller's own row; an admin sees who has one and opens
     theirs with `?person=`. Reads again while a deployment is being applied. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- resolve() makes each address; personSearch adds `?person=` */
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/projects.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    applying,
    deploymentView,
    deployTook,
    inactiveName,
    personSearch,
    shortVersion,
  } from "#lib/projects/model.ts";
  import { deploymentsQuery, targetQuery } from "#lib/projects/queries.ts";
  import { DRIFT_SERVED } from "#lib/projects/served.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const project = $derived(page.params.project ?? "");
  const name = $derived(page.params.target ?? "");
  const person = $derived(page.url.searchParams.get("person") ?? undefined);
  const at = $derived({ ws, project, target: name, person });

  const history = createInfiniteQuery(() => ({
    ...deploymentsQuery(at),
    refetchInterval: (q) => (q.state.data?.pages.some((p) => p.items.some(applying)) ? LIVE_POLL_MS : false),
  }));
  const items = $derived(history.data?.pages.flatMap((p) => p.items) ?? []);
  const busy = $derived(items.some(applying));
  const target = createQuery(() => ({ ...targetQuery(at), refetchInterval: busy ? LIVE_POLL_MS : false }));
  const t = $derived(target.data);
  // The target and its deployments are read apart: once an apply is read as ended, the target is read once more.
  let wasBusy = false;
  $effect(() => {
    if (wasBusy && !busy) untrack(() => void target.refetch());
    wasBusy = busy;
  });

  const missing = $derived(target.error instanceof ApiError && target.error.status === 404);
  const inactive = $derived(t?.current ? inactiveName(t.current.run_as, t.owner) : undefined);
  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), busy ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });
  const title = $derived(m.targetTitle({ project, target: name }));
  const route = "/(app)/w/[ws]/projects/[project]/targets/[target]";
</script>

{#snippet version(id: string, text: string)}
  <a
    href={resolve(`${route}/deployments/[deployment]`, { ws, project, target: name, deployment: id }) +
      personSearch(person)}
  >
    <code>{text}</code>
  </a>
{/snippet}

<svelte:head><title>{title} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.title()}</a>
    <span aria-hidden="true">/</span>
    <span>{project} / {name}</span>
  </nav>
  <div class="k-page-head">
    <div>
      <h1>{missing ? m.notFoundTitle() : title}</h1>
      {#if t}
        <p class="sub qy-head-line">
          <span>{t.per_person ? m.perPerson() : m.shared()}</span>
          {#if t.owner}<span>{m.headOwner({ who: t.owner.name })}</span>{/if}
        </p>
      {/if}
    </div>
    {#if DRIFT_SERVED && t?.current}
      <div class="actions">
        <a class="k-btn" href={resolve(`${route}/drift`, { ws, project, target: name }) + personSearch(person)}>
          {m.seeDrift()}
        </a>
      </div>
    {/if}
  </div>

  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if target.isError}
    <ErrorState read error={target.error} onRetry={() => target.refetch()} />
  {:else if !t}
    <Loading lines={6} />
  {:else}
    {#if person && t.owner}
      <p class="k-callout">
        {m.personRow({ who: t.owner.name })}
        <a href={resolve(route, { ws, project, target: name })}>{m.personOwn()}</a>
      </p>
    {/if}
    {#if inactive}<p class="k-callout k-callout--warn">{m.inactive({ who: inactive })}</p>{/if}

    <section aria-labelledby="pj-current">
      <h2 id="pj-current">{m.currentTitle()}</h2>
      {#if t.current}
        <ul class="jb-facts">
          <li>{@render version(t.current.id, shortVersion(t.current.version))}</li>
          <li>{m.currentBy({ who: t.current.by, time: startedText(t.current.created_at, now, loc) })}</li>
          {#if t.current.run_as}<li>{m.currentRunAs({ who: t.current.run_as.name })}</li>{/if}
        </ul>
      {:else}
        <p class="jb-quiet">{t.per_person && !t.owner ? m.notOwn() : m.notShared()}</p>
      {/if}
    </section>

    <section aria-labelledby="pj-history">
      <h2 id="pj-history">{m.historyTitle()}</h2>
      {#if history.isPending}
        <Loading lines={3} />
      {:else if history.isError}
        <ErrorState read error={history.error} onRetry={() => history.refetch()} />
      {:else if items.length === 0}
        <p class="jb-quiet">{m.historyEmpty()}</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.historyLabel()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colDeployment()}</th>
                <th>{m.colState()}</th>
                <th>{m.colBy()}</th>
                <th>{m.colStarted()}</th>
                <th class="c-opt">{m.colTook()}</th>
              </tr>
            </thead>
            <tbody>
              {#each items as d (d.id)}
                {@const v = deploymentView(d, d.state)}
                {@const took = deployTook(d, now)}
                <tr>
                  <td class="lead" data-label={m.colDeployment()}>
                    {@render version(d.id, shortVersion(d.version))}
                    {#if d.id === t.current?.id}<span class="k-badge k-badge--ok">{m.isCurrent()}</span>{/if}
                    {#if d.rollback_to}<span class="k-badge">{m.isRollback()}</span>{/if}
                  </td>
                  <td data-label={m.colState()}>
                    <span class={badgeClass(v.tone)} class:live={v.busy}>{v.word}</span>
                  </td>
                  <td data-label={m.colBy()}>{d.by}</td>
                  <td data-label={m.colStarted()}>{startedText(d.created_at, now, loc)}</td>
                  <td class="c-opt" data-label={m.colTook()}>
                    {took === undefined ? m.noValue() : durationText(took, loc)}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
          <div class="k-grid-foot">
            <span>{m.historyShown({ count: items.length })}</span>
            {#if history.hasNextPage}
              <button
                class="k-btn k-btn--sm"
                disabled={history.isFetchingNextPage}
                onclick={() => history.fetchNextPage()}
              >
                {m.showMore()}
              </button>
            {/if}
          </div>
        </div>
      {/if}
    </section>

    {#if t.people && t.people.length > 0}
      <section aria-labelledby="pj-people">
        <h2 id="pj-people">{m.peopleTitle()}</h2>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.peopleLabel()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th>{m.colPerson()}</th>
                <th>{m.colDeployed()}</th>
              </tr>
            </thead>
            <tbody>
              {#each t.people as p (p.person.id)}
                <tr>
                  <td class="lead" data-label={m.colPerson()}>
                    <a class="jb-name" href={resolve(route, { ws, project, target: name }) + personSearch(p.person.id)}>
                      {p.person.name}
                    </a>
                    {#if !p.person.active}
                      <span class="k-badge k-badge--warn">{m.personInactive()}</span>
                    {/if}
                  </td>
                  <td data-label={m.colDeployed()}>
                    {#if p.current_deployment}
                      <span class="k-badge">{m.deployed()}</span>
                    {:else}
                      <span class="jb-quiet">{m.notDeployed()}</span>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
          {#if t.people_truncated}
            <div class="k-grid-foot"><span>{m.peopleMore({ shown: nf.format(t.people.length) })}</span></div>
          {/if}
        </div>
      </section>
    {/if}
  {/if}
</div>
