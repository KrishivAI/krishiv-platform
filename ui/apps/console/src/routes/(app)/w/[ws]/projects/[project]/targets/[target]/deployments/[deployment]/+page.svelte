<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A deployment, `/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}`: how far it is, what failed
     first, who deployed it and as whom its jobs run, its resources in the order they are applied with links to their
     jobs, and its files to download while they are stored. Reads again while it is being applied. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- resolve() makes each address; personSearch adds `?person=` */
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/deployment.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as pm from "#lib/i18n/gen/projects.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    applying,
    deploymentView,
    deployTook,
    inactiveName,
    personSearch,
    shortVersion,
  } from "#lib/projects/model.ts";
  import { bundleOf, deploymentQuery } from "#lib/projects/queries.ts";
  import { actionText, jobOf, resourceView } from "#lib/projects/resources.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const project = $derived(page.params.project ?? "");
  const target = $derived(page.params.target ?? "");
  const id = $derived(page.params.deployment ?? "");
  const person = $derived(page.url.searchParams.get("person") ?? undefined);
  const at = $derived({ ws, project, target, person });

  const read = createQuery(() => ({
    ...deploymentQuery(at, id),
    refetchInterval: (q) => (applying(q.state.data) ? LIVE_POLL_MS : false),
  }));
  const d = $derived(read.data);
  const missing = $derived(read.error instanceof ApiError && read.error.status === 404);
  const title = $derived(m.title({ version: d ? shortVersion(d.version) : id }));
  const failed = $derived(d?.resources.filter((r) => r.state === "failed") ?? []);
  const done = $derived(d?.resources.filter((r) => r.state === "done").length ?? 0);
  const inactive = $derived(inactiveName(d?.run_as));

  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), applying(d) ? 1_000 : 60_000);
    return () => clearInterval(timer);
  });

  const files = createMutation(() => ({
    mutationFn: async (version: string) => {
      const url = URL.createObjectURL(await bundleOf(at, id));
      const a = document.createElement("a");
      a.href = url;
      a.download = `${project}-${target}-${shortVersion(version)}.tar`;
      a.click();
      URL.revokeObjectURL(url);
    },
  }));
  const up = "/(app)/w/[ws]/projects/[project]/targets/[target]";
</script>

{#snippet other(deployment: string, text: string)}
  <a href={resolve(`${up}/deployments/[deployment]`, { ws, project, target, deployment }) + personSearch(person)}>
    {text}
  </a>
{/snippet}

{#snippet state()}
  {#if d}
    {@const v = deploymentView(d, d.state)}
    <span class="qy-head-line" role="status">
      <span class={badgeClass(v.tone)} class:live={v.busy}>{v.word}</span>
      {#if d.rollback_to}<span class="k-badge">{pm.isRollback()}</span>{/if}
      {#if d.resources.length > 0}
        <span>{m.progress({ done: nf.format(done), total: nf.format(d.resources.length) })}</span>
      {/if}
    </span>
  {/if}
{/snippet}

{#snippet download()}
  <button class="k-btn" disabled={files.isPending} onclick={() => d && files.mutate(d.version)}>{m.download()}</button>
{/snippet}

<svelte:head><title>{title} · {project} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={missing ? m.notFoundTitle() : title}
    help={d ? m.help() : undefined}
    crumbs={[
      { href: resolve("/(app)/w/[ws]/projects", { ws }), label: pm.title() },
      { href: resolve(up, { ws, project, target }) + personSearch(person), label: `${project} / ${target}` },
    ]}
    badge={d ? state : undefined}
    actions={d?.stored ? download : undefined}
  />

  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search">
      {#snippet actions()}
        <a class="k-btn" href={resolve(up, { ws, project, target }) + personSearch(person)}>{m.backToTarget()}</a>
      {/snippet}
    </Empty>
  {:else if read.isError}
    <ErrorState read error={read.error} onRetry={() => read.refetch()} />
  {:else if !d}
    <Loading lines={6} />
  {:else}
    {@const took = deployTook(d, now)}
    {@const endedAs = d.state === "superseded" && d.outcome !== "done" ? deploymentView(d, d.outcome).word : undefined}
    {#if files.isError}<ErrorState error={files.error} title={m.downloadFailed()} />{/if}
    {#if failed.length > 0}
      <section class="jb-failure" aria-labelledby="pj-failure">
        <h2 id="pj-failure">{m.failureTitle()}</h2>
        {#each failed as r (r.address)}
          <p>
            <code>{r.address}</code>
            {#if r.error_class}<code class="qy-error">{r.error_class}</code>{/if}
            <span>{r.error ?? m.failureNoText()}</span>
          </p>
        {/each}
        {#if d.state === "partial"}<p>{m.partialNote()}</p>{/if}
      </section>
    {/if}
    {#if inactive}<p class="k-callout k-callout--warn">{pm.inactive({ who: inactive })}</p>{/if}

    <Facts
      items={[
        { label: pm.colBy(), value: d.by },
        ...(d.run_as ? [{ label: pm.runAs(), value: d.run_as.name }] : []),
        { label: pm.colStarted(), value: startedText(d.created_at, now, loc) },
        ...(took !== undefined ? [{ label: pm.colTook(), value: durationText(took, loc) }] : []),
        ...(d.previous ? [{ label: m.previous(), value: shortVersion(d.previous) }] : []),
      ]}
    />
    {#if endedAs || d.rollback_to}
      <ul class="jb-facts">
        {#if endedAs}<li>{m.endedAs({ state: endedAs })}</li>{/if}
        {#if d.rollback_to}<li>{@render other(d.rollback_to, m.rollbackTo())}</li>{/if}
      </ul>
    {/if}
    {#if !d.stored}<p class="jb-quiet">{m.filesRemoved()}</p>{/if}

    <section aria-labelledby="pj-resources">
      <h2 id="pj-resources">{m.resourcesTitle()}</h2>
      {#if d.resources.length === 0}
        <p class="jb-quiet">{m.noResources()}</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.resourcesLabel()}>
          <table class="k-grid k-grid--rows">
            <thead>
              <tr>
                <th>{m.colResource()}</th>
                <th>{m.colAction()}</th>
                <th>{m.colState()}</th>
                <th>{m.colError()}</th>
              </tr>
            </thead>
            <tbody>
              {#each d.resources as r (r.address)}
                {@const rv = resourceView(r.state)}
                {@const job = jobOf(r)}
                <tr>
                  <td class="lead">
                    {#if job}
                      <a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job })}>{r.address}</a>
                    {:else}
                      {r.address}
                    {/if}
                  </td>
                  <td>{actionText(r.action)}</td>
                  <td class="state"><span class={badgeClass(rv.tone)}>{rv.word}</span></td>
                  <td class="jb-error" class:none={!r.error_class}>
                    {#if r.error_class}<code class="qy-error">{r.error_class}</code>{:else}{m.noValue()}{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {/if}
</div>
