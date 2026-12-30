<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What can be done with a result, at the right of the line over it: the chart, the CSV, and behind "…" the other
     file, the plan, the messages and sharing the rows. A view other than the rows has a way back to them. -->
<script lang="ts">
  import * as d from "#lib/i18n/gen/downloads.ts";
  import * as s from "#lib/i18n/gen/sql-save.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { downloadHref, downloadName } from "./downloads.ts";
  import type { ResultColumn, ResultView, Statement } from "./model.ts";

  let {
    ws,
    workspace,
    statement,
    columns,
    download,
    file,
    view = $bindable(),
  }: {
    ws: string;
    workspace: string | undefined;
    statement: Statement;
    columns: ResultColumn[];
    /** The statement whose whole result can be downloaded, if it can. */
    download: string | undefined;
    /** The name the downloaded file takes. */
    file: string;
    view: ResultView;
  } = $props();

  const shareable = $derived(
    statement.state === "succeeded" && statement.statement_kind !== "command" && columns.length > 0,
  );
  // The statement whose rows the dialog names: a new run does not change it under the reader's hands.
  let sharing = $state.raw<{ statement: Statement; columns: ResultColumn[] }>();
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- API downloads (same-origin cookie, BP4), not console routes -->
{#if view === "plan" || view === "messages"}
  <button type="button" class="k-btn k-btn--sm k-btn--ghost" onclick={() => (view = "rows")}>{s.showRows()}</button>
{/if}
{#if columns.length > 0}
  <button
    type="button"
    class="k-btn k-btn--sm k-btn--ghost"
    aria-pressed={view === "chart"}
    onclick={() => (view = view === "chart" ? "rows" : "chart")}
  >
    <Icon name="usage" small />{m.tabChart()}
  </button>
{/if}
{#if download}
  <a
    class="k-btn k-btn--sm k-btn--ghost"
    href={downloadHref(workspace, download, "csv")}
    download={downloadName(file, "csv")}
    title={d.downloadKept()}
  >
    <Icon name="down" small />{d.downloadCsv()}
  </a>
{/if}
<MoreMenu name={m.tabsLabel()}>
  {#snippet items(close)}
    {#if download}
      <a
        role="menuitem"
        href={downloadHref(workspace, download, "parquet")}
        download={downloadName(file, "parquet")}
        onclick={close}
      >
        {d.downloadParquet()}
      </a>
    {/if}
    {#each ["plan", "messages"] as const as v (v)}
      <button
        type="button"
        role="menuitem"
        onclick={() => {
          close();
          view = v;
        }}
      >
        {v === "plan" ? m.tabPlan() : m.tabMessages()}
      </button>
    {/each}
    {#if shareable}
      <button
        type="button"
        role="menuitem"
        aria-haspopup="dialog"
        onclick={() => {
          close();
          sharing = { statement, columns };
        }}
      >
        {m.shareResults()}
      </button>
    {/if}
  {/snippet}
</MoreMenu>
{#if sharing}
  {@const it = sharing}
  <Lazy load={() => import("#lib/share/ResultShareDialog.svelte")}>
    {#snippet children(ResultShareDialog)}
      <ResultShareDialog {ws} statement={it.statement} columns={it.columns} onclose={() => (sharing = undefined)} />
    {/snippet}
  </Lazy>
{/if}
