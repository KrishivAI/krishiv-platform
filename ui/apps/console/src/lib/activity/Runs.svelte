<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The list of the Runs page: the runs of every job the person may read, newest first, with the state and the trigger as
     filters in the address. A run opens its own page. Read again every few seconds while one of them is not over. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, keepPreviousData } from "@tanstack/svelte-query";
  import { allRunsQuery } from "#lib/activity/runs-query.ts";
  import { runsSearch } from "#lib/activity/tabs.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/activity.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { principalText, RUN_STATES, runStateView, runTook, triggerKindText, type Run } from "#lib/jobs/model.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import DataTable from "#lib/ui/DataTable.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { TableColumn } from "#lib/ui/table.ts";

  const TRIGGERS = ["cron", "manual", "backfill"] as const;
  type Pages = { state: { data?: { pages: { items: Run[] }[] } } };

  const { ws }: { ws: string } = $props();

  // A value the server does not know would be refused: an address with one shows the whole list.
  const runState = $derived(RUN_STATES.find((s) => s === page.url.searchParams.get("state")));
  const trigger = $derived(TRIGGERS.find((t) => t === page.url.searchParams.get("trigger")));

  const runs = createInfiniteQuery(() => ({
    ...allRunsQuery(ws, { ...(runState ? { state: runState } : {}), ...(trigger ? { trigger } : {}) }),
    placeholderData: keepPreviousData,
    refetchInterval: (q: Pages) =>
      q.state.data?.pages.some((p) => p.items.some((r) => runStateView(r.state).busy)) ? LIVE_POLL_MS : false,
  }));
  const rows = $derived(runs.data?.pages.flatMap((p) => p.items));
  // Read again with every answer, so a run that is still going shows how long it has taken by then.
  const now = $derived(Math.max(runs.dataUpdatedAt, 0) || Date.now());

  function ask(next: { state?: string | undefined; trigger?: string | undefined }) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/runs", { ws }) + runsSearch(next), { replace: true, reset: false });
  }

  const columns: TableColumn<Run>[] = $derived([
    {
      id: "job",
      name: m.colJob(),
      kind: "lead",
      show: "always",
      text: (r) => r.job_name,
      href: (r) => resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: r.job_id, run: r.id }),
    },
    { id: "state", name: m.colState(), kind: "state", show: "always", cell: stateCell },
    { id: "trigger", name: m.colTrigger(), text: (r) => triggerKindText(r.trigger_kind) },
    {
      id: "started",
      name: m.colStarted(),
      text: (r) => (r.started_at ? startedText(r.started_at, now, locale()) : m.notStarted()),
    },
    {
      id: "duration",
      name: m.colDuration(),
      kind: "num",
      text: (r) => {
        const took = runTook(r, now);
        return took === undefined ? undefined : durationText(took, locale());
      },
    },
    { id: "actor", name: m.colRunsAs(), wide: true, text: (r) => (r.actor ? principalText(r.actor) : undefined) },
    {
      id: "version",
      name: m.colVersion(),
      kind: "num",
      show: "optional",
      text: (r) => (r.job_version === undefined ? undefined : String(r.job_version)),
    },
    { id: "run", name: m.colRun(), kind: "data", show: "optional", text: (r) => r.id },
  ]);
</script>

{#snippet stateCell(r: Run)}
  {@const v = runStateView(r.state)}
  <span class={badgeClass(v.tone)}>{v.word}</span>
{/snippet}

<DataTable
  label={m.runsLabel()}
  id="activity-runs"
  key={(r: Run) => r.id}
  {columns}
  list={{
    rows,
    complete: false,
    loading: runs.isFetchingNextPage || runs.isPlaceholderData,
    error: runs.error ?? undefined,
    retry: () => void (runs.isFetchNextPageError ? runs.fetchNextPage() : runs.refetch()),
    more: runs.hasNextPage ? () => void runs.fetchNextPage() : undefined,
  }}
  clearFilters={runState || trigger ? () => ask({}) : undefined}
>
  {#snippet filters()}
    <label class="c-filter">
      {m.filterState()}
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={runState ?? ""}
          onchange={(e) => ask({ state: e.currentTarget.value, trigger })}
        >
          <option value="">{m.any()}</option>
          {#each RUN_STATES as s (s)}<option value={s}>{runStateView(s).word}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="c-filter">
      {m.filterTrigger()}
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={trigger ?? ""}
          onchange={(e) => ask({ state: runState, trigger: e.currentTarget.value })}
        >
          <option value="">{m.any()}</option>
          {#each TRIGGERS as t (t)}<option value={t}>{triggerKindText(t)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
  {/snippet}
  {#snippet empty()}
    <Empty title={m.runsEmptyTitle()} body={m.runsEmptyBody()} icon="hist">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.openJobs()}</a>
      {/snippet}
    </Empty>
  {/snippet}
</DataTable>
