<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One dataset of the version that is deployed: what it reads and what reads it, how a run refreshed it, and the runs
     before. Its name is in the address. The same dialog stands beside the page on a wide screen and lies over it on a
     smaller one, where the page behind it cannot be used. -->
<script lang="ts">
  import { tick } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { badgeClass } from "#lib/computes/badge.ts";
  import * as m from "#lib/i18n/gen/pipelines-flow.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import { datasetHref } from "./address.ts";
  import { historyOf } from "./events.ts";
  import { catalogPath, deployedMembers, memberNamed } from "./graph.ts";
  import { eventsQuery, graphQuery } from "./queries.ts";
  import { methodText, whyText } from "./refresh-text.ts";
  import type { PipelineRun } from "./runs.ts";
  import { runStateText, runStateTone } from "./runs-text.ts";
  import { kindText } from "./text.ts";

  let {
    ws,
    pipeline,
    name,
    run,
    own = false,
  }: { ws: string; pipeline: string; name: string; run?: PipelineRun; own?: boolean } = $props();

  const uid = $props.id();
  const graph = createQuery(() => graphQuery(ws, pipeline));
  const events = createInfiniteQuery(() => eventsQuery(ws, pipeline));

  const members = $derived(graph.data ? deployedMembers(graph.data) : []);
  const member = $derived(memberNamed(members, name));
  const dataset = $derived(member?.dataset);
  const path = $derived(dataset ? catalogPath({ name, dataset }) : undefined);
  const refresh = $derived(run?.refreshes?.find((d) => d.name === name));
  const history = $derived(historyOf(events.data?.pages.flatMap((p) => p.items) ?? [], name));
  const now = Date.now();

  const beside = new MediaQuery("(min-width: 1600px)", false);
  let box = $state<HTMLDialogElement>();
  let title = $state<HTMLElement>();

  // The control that opened the panel has the focus again after it closes. The page behind a drawer cannot take the
  // focus before the drawer is gone, so this waits for that.
  $effect(() => {
    const opener = document.activeElement;
    return () => {
      void tick().then(() => {
        if (opener instanceof HTMLElement && opener !== document.body && opener.isConnected)
          opener.focus({ preventScroll: true });
      });
    };
  });
  $effect(() => {
    if (!box) return;
    if (box.open) box.close();
    if (beside.current) box.show();
    else box.showModal();
  });
  $effect(() => {
    void name;
    void beside.current;
    title?.focus({ preventScroll: true });
  });

  function closed() {
    // It also closes for a moment when the screen's width makes a drawer of the column.
    if (!box?.isConnected || box.open) return;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page's own address, with another query
    void goto(datasetHref(page.url), { reset: false });
  }
</script>

{#snippet names(list: readonly string[])}
  {#if list.length === 0}
    <p class="help">{m.nothing()}</p>
  {:else}
    <ul class="dp-names">
      {#each list as other (other)}
        {@const inside = memberNamed(members, other)?.dataset}
        {@const outside = inside ? undefined : catalogPath({ name: other })}
        <li>
          {#if inside}
            <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page, with another query -->
            <a href={datasetHref(page.url, other)} data-sveltekit-reset="false">{other}</a>
          {:else if outside}
            <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: outside })}>{other}</a>
          {:else}
            {other}
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
{/snippet}

<dialog bind:this={box} class="dp" aria-labelledby="{uid}-title" onclose={closed}>
  <div class="dp-head">
    <h2 id="{uid}-title" bind:this={title} tabindex="-1">{name}</h2>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm" onclick={() => box?.close()}>{m.close()}</button>
  </div>
  <div class="dp-body">
    {#if dataset || refresh}
      <p class="dp-line">
        {#if dataset}<span>{kindText(dataset.kind)}</span>{/if}
        {#if refresh}
          <span class={badgeClass(runStateTone(refresh.state))}>{runStateText(refresh.state)}</span>
        {/if}
        {#if path}<a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path })}>{m.openInCatalog()}</a>{/if}
      </p>
    {/if}

    {#if graph.isError}
      <ErrorState error={graph.error} onRetry={() => void graph.refetch()} />
    {:else if graph.isPending}
      <Loading stage={m.panelLoading()} />
    {:else if !member || !dataset}
      <p class="k-callout">{m.panelGone()}</p>
    {:else}
      <section aria-labelledby="{uid}-reads">
        <h3 id="{uid}-reads">{m.reads()}</h3>
        {@render names(member.reads)}
      </section>
      <section aria-labelledby="{uid}-by">
        <h3 id="{uid}-by">{m.readBy()}</h3>
        {@render names(member.readBy)}
      </section>
    {/if}

    {#if own && refresh}
      {@const why = refresh.error_class ?? whyText(refresh)}
      <section aria-labelledby="{uid}-run">
        <h3 id="{uid}-run">{m.thisRun()}</h3>
        <Facts
          items={[
            { label: m.state(), value: runStateText(refresh.state) },
            ...(refresh.method ? [{ label: m.method(), value: methodText(refresh.method) }] : []),
            ...(why ? [{ label: m.reason(), value: why }] : []),
          ]}
        />
      </section>
    {/if}

    <section aria-labelledby="{uid}-history">
      <h3 id="{uid}-history">{m.history()}</h3>
      {#if events.isError && !events.isFetchNextPageError}
        <ErrorState error={events.error} onRetry={() => void events.refetch()} />
      {:else if events.isPending}
        <Loading />
      {:else}
        {#if history.length === 0}
          <p class="help">{events.hasNextPage ? m.historyNoneYet() : m.historyNone()}</p>
        {:else}
          <!-- svelte-ignore a11y_no_noninteractive_tabindex (a box that scrolls has to take the focus) -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.historyLabel()}>
            <table class="k-grid">
              <thead>
                <tr>
                  <th scope="col">{m.colTime()}</th>
                  <th scope="col">{m.state()}</th>
                  <th scope="col">{m.colRun()}</th>
                </tr>
              </thead>
              <tbody>
                {#each history as h (h.run)}
                  <tr>
                    <td>{startedText(h.at, now, locale())}</td>
                    <td>
                      <span class={badgeClass(runStateTone(h.state))}>{runStateText(h.state)}</span>
                      {#if h.errorClass}<div class="help">{h.errorClass}</div>{/if}
                      {#if h.method}<div class="help">{methodText(h.method)}</div>{/if}
                      {#if h.why}<div class="help">{h.why}</div>
                      {:else if h.fullRefresh !== undefined}
                        <div class="help">{m.fullRefresh({ reason: h.fullRefresh })}</div>
                      {/if}
                    </td>
                    <td>
                      <a href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline, run: h.run })}>
                        {h.run}
                      </a>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
        <More list={events} label={m.older()} />
      {/if}
    </section>
  </div>
</dialog>

<style>
  .dp {
    position: fixed;
    inset: 0 0 0 auto;
    box-sizing: border-box;
    width: 100%;
    max-width: none;
    height: 100dvh;
    max-height: none;
    margin: 0;
    padding: var(--space-4);
    overflow-y: auto;
    border: 0;
    background: var(--surface);
    color: var(--text);
  }
  .dp-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .dp-head h2 {
    margin: 0;
    overflow-wrap: anywhere;
    font-size: var(--t-section);
  }
  .dp-head h2:focus {
    outline: none;
  }
  .dp-body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-6);
    margin-top: var(--space-3);
  }
  .dp-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-3);
    margin: 0;
  }
  .dp-body h3 {
    margin: 0 0 var(--space-2);
  }
  .dp-names {
    margin: 0;
    padding: 0;
    list-style: none;
    overflow-wrap: anywhere;
  }
  @media (min-width: 768px) {
    .dp {
      width: 480px;
      border-left: 1px solid var(--border);
    }
  }
  @media (min-width: 1600px) {
    .dp {
      position: static;
      width: auto;
      height: auto;
      border: 1px solid var(--border);
      border-radius: var(--radius-md);
    }
  }
</style>
