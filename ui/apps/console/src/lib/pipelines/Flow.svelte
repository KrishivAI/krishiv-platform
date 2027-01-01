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
  import { stateIcon } from "#lib/jobs/state-icon.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Graph from "#lib/ui/flow/Graph.svelte";
  import { CARD, layout, type GraphNode } from "#lib/ui/flow/graph.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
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
    quiet = false,
  }: {
    ws: string;
    pipeline: string;
    refreshes: NonNullable<PipelineRun["refreshes"]>;
    /** The version the run used, when the graph stands beside one run. */
    used?: number;
    /** The pipeline's own page: plain cards that say when a table was last updated, a list where the cards do not fit. A table's state
     * stands on its card only when the last update did not bring it up to date. */
    quiet?: boolean;
  } = $props();

  const graph = createQuery(() => graphQuery(ws, pipeline));
  /** What the page leaves for the graph: the sections beside it open, close and are dragged. */
  let width = $state(0);
  /** Three cards side by side, and the room around the graph. */
  const THREE = 3 * CARD.width + 2 * CARD.across + 8;
  const narrow = $derived(width > 0 && width < THREE);
  const now = Date.now();
  const states = $derived(new Map(refreshes.map((d) => [d.name, d])));
  const drawn = $derived(
    graphOf(graph.data ? deployedMembers(graph.data) : [], ({ name, dataset }): Omit<GraphNode, "id" | "title"> => {
      if (!dataset) {
        const path = catalogPath({ name });
        return {
          under: m.outside(),
          icon: path ? "table" : "file",
          ...(path ? { href: resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path }) } : {}),
        };
      }
      const refresh = states.get(name);
      const state = refresh?.state;
      if (quiet && (state === undefined || state === "completed" || state === "not_selected"))
        return { under: nameText(refresh?.committed_at, now, locale()) || kindText(dataset.kind), icon: "table" };
      return {
        under: kindText(dataset.kind),
        ...(state ? { state: { word: runStateText(state), tone: runStateTone(state) } } : {}),
      };
    }),
  );

  /** As the data flows, for a list: the graph's own order from left to right. */
  const inOrder = $derived(quiet && narrow ? layout(drawn.nodes, drawn.edges).cards.map((c) => c.node) : []);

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
  <div class="stack" bind:clientWidth={width}>
    {#if used !== undefined && used !== graph.data.version}
      <p class="k-callout">{m.graphOfNow({ deployed: graph.data.version, used })}</p>
    {/if}
    {#if graph.data.hidden}<p class="help">{m.hidden()}</p>{/if}
    {#if drawn.nodes.length === 0}
      <Empty title={m.graphEmptyTitle()} body={m.graphEmptyBody()} heading={quiet ? 3 : 2} />
    {:else if quiet && narrow}
      <ul class="k-list" aria-label={m.graphLabel()}>
        {#each inOrder as n (n.id)}
          <ListRow
            {...n.state ? stateIcon(n.state) : { icon: n.icon ?? "table" }}
            name={n.title}
            href={n.href}
            onselect={n.href || n.under === m.outside() ? undefined : () => pick(n.id)}
            line={n.state?.word ?? n.under}
          />
        {/each}
      </ul>
    {:else}
      <Graph
        {...drawn}
        {quiet}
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
