<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The graph of the version that is deployed: its datasets with their state in one run, and the tables outside that
     they read. A dataset opens its panel, a table from outside opens in the catalog. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/pipelines-flow.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Graph from "#lib/ui/flow/Graph.svelte";
  import { datasetHref, pickedDataset } from "./address.ts";
  import { catalogPath, deployedMembers, graphOf } from "./graph.ts";
  import { graphQuery } from "./queries.ts";
  import type { PipelineRun } from "./runs.ts";
  import { runStateText, runStateTone } from "./runs-text.ts";
  import { kindText } from "./text.ts";

  let {
    ws,
    pipeline,
    refreshes,
    used,
  }: {
    ws: string;
    pipeline: string;
    refreshes: NonNullable<PipelineRun["refreshes"]>;
    /** The version the run used, when the graph stands beside one run. */
    used?: number;
  } = $props();

  const graph = createQuery(() => graphQuery(ws, pipeline));
  const states = $derived(new Map(refreshes.map((d) => [d.name, d.state])));
  const drawn = $derived(
    graphOf(graph.data ? deployedMembers(graph.data) : [], ({ name, dataset }) => {
      if (!dataset) {
        const path = catalogPath({ name });
        return {
          under: m.outside(),
          ...(path ? { href: resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path }) } : {}),
        };
      }
      const state = states.get(name);
      return {
        under: kindText(dataset.kind),
        ...(state ? { state: { word: runStateText(state), tone: runStateTone(state) } } : {}),
      };
    }),
  );

  function pick(name: string) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page's own address, with another query
    void goto(datasetHref(page.url, name), { reset: false });
  }
</script>

{#if graph.isError}
  <ErrorState error={graph.error} onRetry={() => void graph.refetch()} />
{:else if graph.isPending}
  <Loading />
{:else}
  <div class="stack">
    {#if used !== undefined && used !== graph.data.version}
      <p class="k-callout">{m.graphOfNow({ deployed: graph.data.version, used })}</p>
    {/if}
    {#if graph.data.hidden}<p class="help">{m.hidden()}</p>{/if}
    {#if drawn.nodes.length === 0}
      <Empty title={m.graphEmptyTitle()} body={m.graphEmptyBody()} heading={2} />
    {:else}
      <Graph
        {...drawn}
        label={m.graphLabel()}
        nodeHead={m.dataset()}
        beforeHead={m.reads()}
        afterHead={m.readBy()}
        selected={pickedDataset(page.url)}
        onselect={pick}
      />
    {/if}
  </div>
{/if}
