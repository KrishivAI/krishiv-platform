<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The middle of a pipeline's page: what broke its last update, its tables, and its updates as a list. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/pipelines-page.ts";
  import * as runText from "#lib/i18n/gen/pipelines-runs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { stateIcon } from "#lib/jobs/state-icon.ts";
  import { atText, longText, nameText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import Flow from "./Flow.svelte";
  import { principalInside } from "./people.ts";
  import { runQuery } from "./queries.ts";
  import { runStateText, runStateTone } from "./runs-text.ts";
  import { firstFailed, going, workedMs, type PipelineRun } from "./runs.ts";
  import Split from "./Split.svelte";

  let {
    ws,
    pipeline,
    me,
    deployed,
    runs,
    now,
    more,
  }: {
    ws: string;
    pipeline: string;
    me: string | undefined;
    /** A version is live: only then the server knows the tables. */
    deployed: boolean;
    /** The updates, newest first. */
    runs: readonly PipelineRun[];
    now: number;
    /** Reads the next page, while there is one. */
    more: { busy: boolean; failed: unknown; read: () => void } | undefined;
  } = $props();

  /** How many updates the list has before "Show more". */
  const FIRST = 5;
  const loc = $derived(locale());
  const href = (run: string) => resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline, run });

  // Only one run read alone names its tables.
  const last = $derived(runs[0]);
  const read = createQuery(() => ({
    ...runQuery(ws, pipeline, last?.id ?? ""),
    enabled: last !== undefined,
    refetchInterval: (q: { state: { data?: PipelineRun } }) => (going(q.state.data) ? LIVE_POLL_MS : (false as const)),
  }));
  // The list may say that the run has ended before the run itself is read again.
  const ended = $derived(last !== undefined && !going(last));
  $effect(() => {
    if (ended && going(read.data)) void read.refetch();
  });
  const refreshes = $derived(read.data?.refreshes ?? []);
  const broke = $derived(last?.state === "failed" ? last : undefined);
  const table = $derived(broke ? firstFailed(refreshes)?.name : undefined);

  let all = $state(false);
  const listed = $derived(all ? runs : runs.slice(0, FIRST));

  /** "48 seconds", "Failed after 6 seconds", "Running"; which tables, when not all; who, when it was not a trigger. */
  function runLine(r: PipelineRun): string {
    const word = runStateText(r.state);
    const ms = going(r) ? undefined : workedMs(r, now);
    const took = ms === undefined ? undefined : longText(ms, loc);
    const went = took === undefined ? word : r.state === "completed" ? took : m.endedAfter({ state: word, took });
    return [
      went,
      ...(r.all_datasets ? [] : [r.datasets.length > 0 ? m.chosen({ count: r.datasets.length }) : m.chosenHidden()]),
      ...(r.trigger === "manual" ? [m.startedBy({ name: principalInside(r.requested_by, me) })] : []),
    ].join(" · ");
  }
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- `href` resolves it -->
{#if broke}
  <section class="k-error" aria-labelledby="pl-broke">
    <Icon name="err" />
    <h2 id="pl-broke" class="jb-broke">{table ? m.brokeTable({ name: table }) : m.broke()}</h2>
    {#if broke.error_message}<p class="jb-broke">{broke.error_message}</p>
    {:else if broke.error_message_withheld}<p>{runText.errorWithheld()}</p>{/if}
    <p>{m.failedAt({ time: atText(broke.started_at ?? broke.queued_at, now, loc) })}</p>
    <div class="acts"><a class="k-btn" href={href(broke.id)}>{m.seeUpdate()}</a></div>
  </section>
{/if}

{#if deployed}
  <section class="jb-part" aria-labelledby="pl-tables">
    <h2 id="pl-tables">{m.tables()}</h2>
    {#if read.isError}<ErrorState read error={read.error} onRetry={() => void read.refetch()} />{/if}
    <Split {ws} {pipeline} run={read.data}>
      <Flow {ws} {pipeline} {refreshes} quiet />
    </Split>
  </section>
{/if}

<section class="jb-part" aria-labelledby="pl-updates">
  <h2 id="pl-updates">{m.lastUpdates()}</h2>
  {#if runs.length === 0}
    <Empty title={m.noUpdatesTitle()} body={m.noUpdatesBody()} icon="hist" heading={3} />
  {:else}
    <ul class="k-list" aria-label={m.updatesLabel()}>
      {#each listed as r (r.id)}
        <ListRow
          {...stateIcon({ word: runStateText(r.state), tone: runStateTone(r.state) })}
          name={nameText(r.started_at ?? r.queued_at, now, loc) || r.id}
          href={href(r.id)}
          line={runLine(r)}
        />
      {/each}
    </ul>
    {#if more?.failed}<ErrorState error={more.failed} title={m.moreFailed()} />{/if}
    {#if listed.length < runs.length || more}
      <div class="jb-more">
        <button
          class="k-btn k-btn--sm"
          disabled={more?.busy}
          onclick={() => {
            if (all) more?.read();
            else all = true;
          }}
        >
          {m.showMore()}
        </button>
      </div>
    {/if}
  {/if}
</section>
