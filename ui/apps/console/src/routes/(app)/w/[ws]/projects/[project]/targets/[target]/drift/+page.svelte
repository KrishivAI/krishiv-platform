<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The changes outside a project, `/w/{ws}/projects/{project}/targets/{target}/drift`: what was edited or deleted in
     the workspace since the target was deployed, each field as deployed and as it is now. The server compares when
     asked; the page asks again while a deployment is being applied. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- resolve() makes each address; personSearch adds `?person=` */
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/drift.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as pm from "#lib/i18n/gen/projects.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { driftRows, valueTexts } from "#lib/projects/drift.ts";
  import { applying, personSearch, shortVersion } from "#lib/projects/model.ts";
  import { driftQuery, type Drift } from "#lib/projects/queries.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const project = $derived(page.params.project ?? "");
  const target = $derived(page.params.target ?? "");
  const person = $derived(page.url.searchParams.get("person") ?? undefined);

  const read = createQuery(() => ({
    ...driftQuery({ ws, project, target, person }),
    refetchInterval: (q) => (applying(q.state.data?.deployment) ? LIVE_POLL_MS : false),
  }));
  const d = $derived(read.data);
  const rows = $derived(driftRows(d?.items ?? []));
  const missing = $derived(read.error instanceof ApiError && read.error.status === 404);
  const loc = $derived(locale());
  /** The rows whose long values are shown whole, each with its page: another target starts with every value cut. */
  let whole = $state<string[]>([]);
  const rowId = (key: string) => `${page.url.pathname}${page.url.search} ${key}`;
  const toggle = (id: string) => (whole = whole.includes(id) ? whole.filter((w) => w !== id) : [...whole, id]);
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  const up = "/(app)/w/[ws]/projects/[project]/targets/[target]";
</script>

{#snippet value(text: string | undefined, hidden: boolean)}
  {#if hidden}
    <span class="jb-quiet">{m.hidden()}</span>
  {:else if text === undefined}
    <span class="jb-quiet">{m.notSet()}</span>
  {:else}
    <code>{text}</code>
  {/if}
{/snippet}

{#snippet found(answer: Drift)}
  {#if !answer.deployment}
    <p class="jb-quiet">{m.notDeployed()}</p>
  {:else}
    {#if applying(answer.deployment)}
      <p class="k-callout">{m.applying()}</p>
    {:else if answer.deployment.state === "partial"}
      <p class="k-callout k-callout--warn">{m.partial()}</p>
    {/if}
    <ul class="jb-facts">
      <li>{m.against({ version: shortVersion(answer.deployment.version) })}</li>
      <li><span role="status">{m.checked({ time: startedText(answer.checked_at, now, loc) })}</span></li>
    </ul>
    {#if rows.length === 0}
      <Empty title={m.noneTitle()} body={m.noneBody()} icon="check" />
    {:else}
      <p class="summary">{m.summary({ count: answer.items.length })} {m.next()}</p>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.tableLabel()}>
        <table class="k-grid k-grid--cards pj-drift">
          <thead>
            <tr>
              <th>{m.colObject()}</th>
              <th>{m.colField()}</th>
              <th>{m.colDeployed()}</th>
              <th>{m.colNow()}</th>
            </tr>
          </thead>
          <tbody>
            {#each rows as r (r.key)}
              {@const f = r.field}
              {@const full = valueTexts(f?.deployed, f?.now, Infinity)}
              {@const short = valueTexts(f?.deployed, f?.now)}
              {@const cut = !f?.hidden && short.some((text, i) => text !== full[i])}
              {@const open = whole.includes(rowId(r.key))}
              {@const [was, is] = open ? full : short}
              <tr>
                <td class="lead" data-label={m.colObject()}>
                  {#if r.job}
                    <a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: r.job })}>{r.address}</a>
                  {:else}
                    {r.address}
                  {/if}
                </td>
                <td data-label={m.colField()}>
                  {f?.name ?? pm.noValue()}
                  {#if cut}
                    <button
                      class="k-btn k-btn--sm"
                      aria-label={(open ? m.shortenOf : m.showWholeOf)({ address: r.address, field: f?.name ?? "" })}
                      onclick={() => toggle(rowId(r.key))}
                    >
                      {open ? m.shorten() : m.showWhole()}
                    </button>
                  {/if}
                </td>
                <td class="value" data-label={m.colDeployed()}>
                  {#if f}{@render value(was, f.hidden)}{:else}{pm.noValue()}{/if}
                </td>
                <td class="value" data-label={m.colNow()}>
                  {#if r.gone}
                    <span class="k-badge k-badge--warn">{m.deleted()}</span>
                  {:else if f}
                    {@render value(is, f.hidden)}
                  {:else}
                    {pm.noValue()}
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {project} / {target} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{pm.title()}</a>
    <span aria-hidden="true">/</span>
    <a href={resolve(up, { ws, project, target }) + personSearch(person)}>{project} / {target}</a>
    <span aria-hidden="true">/</span>
    <span>{m.title()}</span>
  </nav>
  <div class="k-page-head">
    <div>
      <h1>{missing ? pm.notFoundTitle() : m.title()}</h1>
      {#if !missing}<p class="sub">{m.intro({ project, target })}</p>{/if}
    </div>
    {#if d?.deployment && !missing}
      <div class="actions">
        <button class="k-btn" disabled={read.isFetching} onclick={() => read.refetch()}>{m.checkAgain()}</button>
      </div>
    {/if}
  </div>

  {#if missing}
    <Empty title={pm.notFoundTitle()} body={pm.notFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/projects", { ws })}>{pm.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if read.isError && !d}
    <ErrorState read error={read.error} onRetry={() => read.refetch()} />
  {:else if !d}
    <Loading lines={6} />
  {:else}
    {#if read.isError}<ErrorState error={read.error} onRetry={() => read.refetch()} />{/if}
    {@render found(d)}
  {/if}
</div>

<style>
  /* A value may be a whole query or a list of tasks: it keeps its line breaks and wraps in its column. */
  .pj-drift td {
    height: auto;
    vertical-align: top;
  }
  .pj-drift td.value {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .pj-drift td.value code {
    white-space: pre-wrap;
  }
  /* On a narrow screen a long value does not squeeze the label beside it. */
  .pj-drift td::before {
    flex: none;
  }
  .k-callout,
  .summary {
    margin-block-end: var(--space-3);
  }
</style>
