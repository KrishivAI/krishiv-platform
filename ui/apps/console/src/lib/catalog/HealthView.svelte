<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table's Health tab: its grade and score with the date of the figures, then the reasons, worst first. A check that
     is not known says why, and is never shown as fine. Every number comes from the server. Its own chunk. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/tablehealth.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import MaintenancePanel from "#lib/maintenance/MaintenancePanel.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { figures, healthQuery, isEmpty, noGradeCause, reasons, type Figure } from "./tablehealth.ts";

  let { ws, id, dateText }: { ws: string; id: string; dateText: (iso: string) => string } = $props();

  const q = createQuery(() => healthQuery(ws, id));
  const h = $derived(q.data);
  const rows = $derived(h ? reasons(h) : []);
  const unknown = $derived(rows.some((r) => r.level === "unknown"));

  // The grade in words: the letter and the colour alone do not say it.
  const GRADE = { A: m.gradeA, B: m.gradeB, C: m.gradeC, D: m.gradeD, F: m.gradeF };
  const GRADE_BADGE = { A: "ok", B: "ok", C: "warn", D: "err", F: "err" };
  const LEVEL = { critical: m.critical, warning: m.warning, unknown: m.unknown };
  const LEVEL_BADGE = { critical: "err", warning: "warn", unknown: "info" };
  const CHECK = {
    small_files: { name: m.smallFiles, limit: m.smallFilesLimit, todo: m.smallFilesDo },
    many_files: { name: m.manyFiles, limit: m.manyFilesLimit, todo: m.manyFilesDo },
    delete_files: { name: m.deleteFiles, limit: m.deleteFilesLimit, todo: m.deleteFilesDo },
    snapshots: { name: m.snapshots, limit: m.snapshotsLimit, todo: m.snapshotsDo },
    manifests: { name: m.manifests, limit: m.manifestsLimit, todo: m.manifestsDo },
    orphan_files: { name: m.orphanFiles, limit: m.orphanFilesLimit, todo: m.orphanFilesDo },
  };
  const CAUSE = {
    not_recorded: m.notRecorded,
    inconsistent: m.inconsistent,
    unreadable: m.unreadable,
    not_measured: m.notMeasured,
  };
  const NO_GRADE = {
    not_recorded: m.noGradeNext,
    inconsistent: m.noGradeInconsistent,
    unreadable: m.noGradeUnreadable,
    not_measured: m.noGradeNext,
  };
  const FIGURE: Record<Figure, (value: number) => string> = {
    data_files: (count) => m.dataFiles({ count }),
    delete_files: (count) => m.deleteFilesCount({ count }),
    total_bytes: (n) => m.totalBytes({ size: dataBytes(n, locale()) }),
    snapshots: (count) => m.snapshotsCount({ count }),
    manifests: (count) => m.manifestsCount({ count }),
  };
</script>

<section aria-label={m.title()}>
  {#if q.isPending}
    <Loading />
  {:else if q.isError || !h}
    <ErrorState read error={q.error} onRetry={() => q.refetch()} />
  {:else}
    <dl class="h-facts">
      <div>
        <dt>{m.grade()}</dt>
        <dd>
          {#if h.grade}
            <span class="h-graded">
              <span class="h-grade">{h.grade}</span>
              <span class="k-badge k-badge--{GRADE_BADGE[h.grade]}">{GRADE[h.grade]()}</span>
            </span>
          {:else}
            {m.noGrade()}
            <span class="h-note">{NO_GRADE[noGradeCause(h) ?? "not_recorded"]()}</span>
          {/if}
        </dd>
      </div>
      {#if h.score != null}
        <div>
          <dt>{m.score()}</dt>
          <dd>{m.scoreOf({ score: h.score })}</dd>
        </div>
      {/if}
      <div>
        <dt>{m.asOf()}</dt>
        <dd>{h.committed_at ? dateText(h.committed_at) : isEmpty(h) ? m.asOfEmpty() : m.asOfUnknown()}</dd>
      </div>
    </dl>

    <h3 class="h-title" id="h-reasons">{m.reasons()}</h3>
    {#if !rows.some((r) => r.level !== "unknown") && h.score != null}
      <Empty title={m.none()} body={m.noneBody()} icon="db" />
    {/if}
    {#if rows.length > 0}
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--cards" aria-labelledby="h-reasons">
          <thead>
            <tr>
              <th scope="col">{m.colCheck()}</th>
              <th scope="col">{m.colLevel()}</th>
              <th scope="col">{m.colMeasured()}</th>
              <th scope="col">{m.colLimit()}</th>
              <th scope="col">{m.colDo()}</th>
            </tr>
          </thead>
          <tbody>
            {#each rows as r (r.check)}
              <tr>
                <td class="lead">{CHECK[r.check].name()}</td>
                <td data-label={m.colLevel()}>
                  <span class="k-badge k-badge--{LEVEL_BADGE[r.level]}">{LEVEL[r.level]()}</span>
                </td>
                <td data-label={m.colMeasured()}>
                  {#if r.level === "unknown"}
                    <span aria-hidden="true">–</span><span class="sr-only">{m.unknown()}</span>
                  {:else}
                    <span class="h-figures">
                      {#each figures(h, r.check) as f (f.figure)}<span>{FIGURE[f.figure](f.value)}</span>{/each}
                    </span>
                  {/if}
                </td>
                <td data-label={m.colLimit()}>{CHECK[r.check].limit()}</td>
                <td data-label={m.colDo()}>
                  {r.level === "unknown" ? CAUSE[r.cause ?? "not_measured"]() : CHECK[r.check].todo()}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if unknown && h.score != null}<p class="h-note">{m.unknownNote()}</p>{/if}
    {/if}
  {/if}
</section>
<MaintenancePanel {ws} table={id} />

<style>
  .h-facts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3) var(--space-6);
    margin: 0 0 var(--space-4);
  }
  .h-facts > div {
    max-width: 22rem;
  }
  .h-facts dt,
  .h-note {
    color: var(--text-2);
    font-size: 13px;
  }
  .h-facts dd {
    margin: 0;
  }
  .h-graded {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
  }
  .h-grade {
    font-size: 20px;
    font-weight: 600;
    line-height: 28px;
  }
  .h-title {
    margin: 0 0 var(--space-2);
    font-size: 14px;
  }
  .h-facts .h-note {
    display: block;
  }
  .h-figures {
    display: inline-grid;
    white-space: nowrap;
  }
  p.h-note {
    margin: var(--space-2) 0 0;
  }
  /* The limits and the advice are sentences: they wrap, where a grid's cells otherwise stay on one line. */
  td {
    white-space: normal;
    vertical-align: top;
  }
  td.lead,
  td::before {
    white-space: nowrap;
  }
  @media (min-width: 768px) {
    td {
      padding-block: var(--space-2);
    }
  }
</style>
