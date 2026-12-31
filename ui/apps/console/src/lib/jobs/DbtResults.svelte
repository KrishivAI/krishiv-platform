<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How each model, test, seed and snapshot of one attempt of a dbt task ended: those that went wrong first. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import type { components } from "#lib/api/schema.gen.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import * as d from "#lib/i18n/gen/jobs-dbt.ts";
  import * as m from "#lib/i18n/gen/jobs-run.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { LogOf } from "./log.ts";
  import { taskDbtResultsQuery } from "./queries.ts";

  let { of }: { of: LogOf } = $props();

  type Node = components["schemas"]["DbtNode"];
  const results = createQuery(() => taskDbtResultsQuery(of));
  const title = $derived(d.dbtTitle({ task: of.task }));

  function stateView(state: string): { word: string; tone: "ok" | "err" | "warn" | "plain" } {
    switch (state) {
      case "success":
        return { word: d.dbtSuccess(), tone: "ok" };
      case "error":
        return { word: d.dbtError(), tone: "err" };
      case "fail":
        return { word: d.dbtFail(), tone: "err" };
      case "warn":
        return { word: d.dbtWarn(), tone: "warn" };
      case "skipped":
        return { word: d.dbtSkipped(), tone: "plain" };
      default:
        return { word: state, tone: "plain" };
    }
  }
  const rank = (n: Node) => ({ err: 0, warn: 1, ok: 2, plain: 2 })[stateView(n.state).tone];
  // A stable sort: beside that, dbt's own order stays.
  const nodes = $derived((results.data?.nodes ?? []).toSorted((a, b) => rank(a) - rank(b)));

  // A project can have thousands: they are drawn a page at a time.
  const PAGE = 100;
  let most = $state(PAGE);
</script>

<section class="jb-log">
  <header>
    <h3>{title}</h3>
    <span class="jb-quiet">
      {of.pass > 0 ? m.logAttemptPass({ n: of.attempt, pass: of.pass }) : m.logAttempt({ n: of.attempt })}
    </span>
  </header>
  {#if results.isError}
    <ErrorState read error={results.error} onRetry={() => results.refetch()} />
  {:else if !results.data}
    <Loading />
  {:else if results.data.state !== "available"}
    <p class="jb-quiet">{d.dbtUnavailable({ reason: results.data.reason ?? results.data.state })}</p>
  {:else if nodes.length === 0}
    <p class="jb-quiet">{d.dbtNone()}</p>
  {:else}
    <!-- A run of tests alone has no model to count. -->
    {#if results.data.models_total > 0}
      <p class="jb-quiet">
        {d.dbtModels({ count: results.data.models_total })}{#if results.data.models_failed > 0}, {d.dbtModelsFailed({
            count: results.data.models_failed,
          })}{/if}
      </p>
    {/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={title}>
      <table class="k-grid k-grid--rows">
        <thead>
          <tr>
            <th>{d.dbtColName()}</th>
            <th>{d.dbtColState()}</th>
            <th>{d.dbtColKind()}</th>
            <th>{d.dbtColTook()}</th>
            <th>{d.dbtColRows()}</th>
          </tr>
        </thead>
        <tbody>
          {#each nodes.slice(0, most) as node, i (i)}
            {@const v = stateView(node.state)}
            <tr>
              <td class="lead">
                <span class="jb-name">{node.name}</span>
                {#if node.message && (v.tone === "err" || v.tone === "warn")}
                  <span class="jb-quiet jb-dbt-message">{node.message}</span>
                {/if}
              </td>
              <td class="state"><span class={badgeClass(v.tone)}>{v.word}</span></td>
              <td data-label={d.dbtColKind()}>{node.kind}</td>
              <td data-label={d.dbtColTook()}>{durationText(node.seconds * 1000, locale())}</td>
              <td data-label={d.dbtColRows()}>{node.rows == null ? "—" : node.rows.toLocaleString(locale())}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if nodes.length > most}
        <div class="k-grid-foot">
          <button class="k-btn k-btn--sm" type="button" onclick={() => (most += PAGE)}>{d.dbtMore()}</button>
        </div>
      {/if}
    </div>
  {/if}
</section>
