<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An object's page under the lookup: read by id, its comment changed on
     the version shown (If-Match; a 412 is "Changed since you opened it"), and the tabs Files (volumes; FilesView, its own chunk), Definition (metric views; MetricView, its own chunk), Columns, Details, History and Branches (tables; a chunk each).
     Sample (SampleView) runs on the person's compute; Grants (GrantsView, its own chunk) lists and changes the object's
     grants. Lineage (LineageView, its own chunk) and Rename and Drop (ObjectActions, its own chunk) are for tables and
     views, once `LINEAGE_SERVED`. The tab is kept in the address (`?tab=`). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as s from "#lib/i18n/gen/states.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import {
    branchable,
    detailRows,
    HAS_COLUMNS,
    HAS_LINEAGE,
    keepsVersions,
    nameParts,
    SAMPLED,
    setComment,
  } from "./objects.ts";
  import { withoutDefinition } from "./metricview.ts";
  import SampleView from "./SampleView.svelte";
  import { LINEAGE_SERVED } from "./served.ts";
  import type { DropAnswer } from "#lib/lineage/lineage.ts";
  import { objectQuery, ownerQuery, ownerText } from "./queries.ts";

  let { ws, id, ondropped }: { ws: string; id: string; ondropped?: () => void } = $props();

  const client = useQueryClient();
  // What the drop answered. The object itself is gone, so its page is not read again.
  let dropped = $state.raw<DropAnswer>();
  const object = createQuery(() => ({ ...objectQuery(ws, id), enabled: dropped === undefined, retry: false }));
  const o = $derived(object.data);
  const owner = createQuery(() => ownerQuery(ws, o));
  const isMetricView = $derived(o?.kind === "metric_view");
  const isTable = $derived(o?.kind === "table");

  const hasLineage = $derived(LINEAGE_SERVED && HAS_LINEAGE.includes(o?.kind ?? ""));
  function gone(answer: DropAnswer, schema: string) {
    dropped = answer;
    ondropped?.();
    // Whatever was read of the workspace's objects is read again when it is next shown; the open list now.
    void client.invalidateQueries({ queryKey: ["w", ws, "object"], refetchType: "none" });
    void client.invalidateQueries({ queryKey: keys.objects(ws, schema) });
  }

  type Tab = "files" | "definition" | "columns" | "sample" | "details" | "history" | "branches" | "lineage" | "grants";
  const ALL: readonly Tab[] = [
    "files",
    "definition",
    "columns",
    "sample",
    "details",
    "history",
    "branches",
    "lineage",
    "grants",
  ];
  const TABS = $derived(
    ALL.filter((t) =>
      t === "files"
        ? o?.kind === "volume"
        : t === "definition"
          ? isMetricView
          : t === "columns"
            ? HAS_COLUMNS.includes(o?.kind ?? "") && !(isMetricView && o?.columns === undefined)
            : t === "sample"
              ? SAMPLED.includes(o?.kind ?? "")
              : t === "branches"
                ? isTable && branchable(o?.details)
                : t === "lineage"
                  ? hasLineage
                  : t !== "history" || isTable,
    ),
  );
  const fromUrl = page.url.searchParams.get("tab") as Tab | null;
  let chosen = $state<Tab | undefined>(fromUrl && ALL.includes(fromUrl) ? fromUrl : undefined);
  const tab = $derived<Tab>(chosen && TABS.includes(chosen) ? chosen : (TABS[0] ?? "details"));
  const label: Record<Tab, () => string> = {
    files: m.tabFiles,
    definition: m.tabDefinition,
    columns: m.tabColumns,
    sample: m.tabSample,
    details: m.tabDetails,
    history: m.tabHistory,
    branches: m.tabBranches,
    lineage: m.tabLineage,
    grants: m.tabGrants,
  };
  function choose(t: Tab) {
    chosen = t;
    const url = new URL(page.url.href);
    if (t === TABS[0]) url.searchParams.delete("tab");
    else url.searchParams.set("tab", t);
    url.searchParams.delete("prefix");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }
  function tabKey(e: KeyboardEvent) {
    const at = TABS.indexOf(tab);
    const step = e.key === "ArrowRight" ? 1 : e.key === "ArrowLeft" ? TABS.length - 1 : 0;
    if (step === 0) return;
    e.preventDefault();
    const to = TABS[(at + step) % TABS.length] ?? tab;
    choose(to);
    document.getElementById(`tab-${to}`)?.focus();
  }

  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const dateText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? when.format(t) : iso;
  };

  // The comment, changed on the version it was read at when the edit began: the object may be read again meanwhile.
  let editVersion = 0;
  let editing = $state(false);
  let draft = $state("");
  let saving = $state(false);
  let commentError = $state<unknown>();
  let saved = $state(false);
  function startEdit() {
    if (!o) return;
    draft = o.comment ?? "";
    editVersion = o.version;
    commentError = undefined;
    saved = false;
    editing = true;
  }
  async function save() {
    if (!o) return;
    saving = true;
    commentError = undefined;
    try {
      const next = await setComment(ws, o.id, editVersion, draft.trim() === "" ? null : draft);
      client.setQueryData(keys.object(ws, o.id), next);
      editing = false;
      saved = true;
    } catch (e) {
      commentError = e;
    } finally {
      saving = false;
    }
  }
  const changed = $derived(commentError instanceof ApiError && commentError.status === 412);
  async function reload() {
    const now = await object.refetch();
    if (!now.isSuccess) return;
    editVersion = now.data.version;
    commentError = undefined;
  }

  const details = $derived(
    detailRows((isMetricView ? withoutDefinition(o?.details) : o?.details) ?? {}, (n) => dataBytes(n, locale())),
  );

  // Loaded when first shown.
  const filesView = () => import("./FilesView.svelte");
  const metricView = () => import("./MetricView.svelte");
  const historyView = () => import("./HistoryView.svelte");
  const branchesView = () => import("./BranchesView.svelte");
  const grantsView = () => import("./GrantsView.svelte");
  const lineageView = () => import("#lib/lineage/LineageView.svelte");
  const droppedView = () => import("#lib/lineage/Dropped.svelte");
  const objectActions = () => import("#lib/lineage/ObjectActions.svelte");
</script>

{#if dropped}
  <Lazy load={droppedView} loading={Loading}>
    {#snippet children(Dropped)}
      {#if dropped}<Dropped {ws} {dropped} />{/if}
    {/snippet}
  </Lazy>
{:else if object.isPending}
  <Loading />
{:else if object.isError}
  <ErrorState read error={object.error} title={m.objectNotFound()} onRetry={() => object.refetch()} />
{:else if o}
  <div class="o-head">
    <p class="o-meta" aria-busy={owner.isLoading}>
      {m.objectMeta({ kind: o.kind, owner: ownerText(owner, o.owner), when: dateText(o.updated_at) })}
    </p>
    {#if editing}
      <form
        class="o-comment"
        onsubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <label for="o-comment">{m.commentLabel()}</label>
        <textarea id="o-comment" class="k-textarea" rows="2" bind:value={draft}></textarea>
        <div class="o-actions">
          <button class="k-btn k-btn--primary" type="submit" disabled={saving}>{m.commentSave()}</button>
          <button class="k-btn k-btn--ghost" type="button" onclick={() => (editing = false)}>{s.cancel()}</button>
        </div>
      </form>
      {#if commentError}
        <ErrorState error={commentError} onRetry={changed ? reload : save} />
      {/if}
    {:else}
      <p class="o-comment-text">
        {o.comment ?? m.commentNone()}
        <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={startEdit}>{m.commentEdit()}</button>
      </p>
      {#if saved}<p role="status">{m.commentSaved()}</p>{/if}
    {/if}
    {#if hasLineage}
      <Lazy load={objectActions} loading={Loading}>
        {#snippet children(ObjectActions)}
          <ObjectActions {ws} {o} ondropped={(answer) => gone(answer, o.schema_id)} />
        {/snippet}
      </Lazy>
    {/if}
  </div>

  <div class="k-tabs o-tabs" role="tablist" aria-label={m.tabsLabel()}>
    {#each TABS as t (t)}
      <button
        class="k-tab"
        role="tab"
        id="tab-{t}"
        aria-selected={tab === t}
        aria-controls="panel-{t}"
        tabindex={tab === t ? 0 : -1}
        onclick={() => choose(t)}
        onkeydown={tabKey}
      >
        {label[t]()}
      </button>
    {/each}
  </div>

  <div id="panel-{tab}" role="tabpanel" aria-labelledby="tab-{tab}" class="o-panel">
    {#if tab === "files"}
      <Lazy load={filesView} loading={Loading}>
        {#snippet children(FilesView)}
          <FilesView {ws} vol={o.id} name={o.name} fullName={o.full_name} versioned={keepsVersions(o.details)} />
        {/snippet}
      </Lazy>
    {:else if tab === "definition"}
      <Lazy load={metricView} loading={Loading}>
        {#snippet children(MetricView)}
          <MetricView {ws} details={o.details} columns={o.columns} />
        {/snippet}
      </Lazy>
    {:else if tab === "columns"}
      {#if (o.columns ?? []).length === 0}
        <Empty title={m.columnsNone()} body="" icon="db" />
      {:else}
        <div class="k-grid-wrap">
          <table class="k-grid k-grid--cards">
            <thead>
              <tr><th>{m.colName()}</th><th>{m.colType()}</th><th>{m.colNulls()}</th><th>{m.colComment()}</th></tr>
            </thead>
            <tbody>
              {#each o.columns ?? [] as c (c.name)}
                <tr>
                  <td class="lead">
                    {c.name}{#if c.masked}<span class="k-badge k-badge--warn o-masked">{m.maskedForYou()}</span>{/if}
                  </td>
                  <td data-label={m.colType()}><code>{c.type}</code></td>
                  <td data-label={m.colNulls()}>{c.nullable === false ? m.nullsNo() : m.nullsYes()}</td>
                  <td data-label={m.colComment()}>{c.comment ?? ""}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {:else if tab === "details"}
      {#if details.length === 0}
        <Empty title={m.detailsNone()} body="" icon="db" />
      {:else}
        <dl class="o-details">
          {#each details as d (d.key)}<dt>{d.key}</dt>
            <dd>{d.value}</dd>{/each}
        </dl>
      {/if}
    {:else if tab === "history"}
      <Lazy load={historyView} loading={Loading}>
        {#snippet children(HistoryView)}
          <HistoryView {ws} id={o.id} name={o.full_name} {dateText} />
        {/snippet}
      </Lazy>
    {:else if tab === "branches"}
      <Lazy load={branchesView} loading={Loading}>
        {#snippet children(BranchesView)}
          <BranchesView {ws} table={{ id: o.id, name: o.full_name }} />
        {/snippet}
      </Lazy>
    {:else if tab === "lineage"}
      <Lazy load={lineageView} loading={Loading}>
        {#snippet children(LineageView)}
          {#key o.id}
            <LineageView {ws} id={o.id} name={o.full_name} columns={(o.columns ?? []).map((c) => c.name)} {dateText} />
          {/key}
        {/snippet}
      </Lazy>
    {:else if tab === "sample"}
      <SampleView {ws} parts={nameParts(o.full_name)} />
    {:else}
      <Lazy load={grantsView} loading={Loading}>
        {#snippet children(GrantsView)}
          <GrantsView {ws} object="{o.kind}/{o.id}" />
        {/snippet}
      </Lazy>
    {/if}
  </div>
{/if}

<style>
  .o-head {
    display: grid;
    gap: var(--space-2);
    margin-bottom: var(--space-4);
  }
  .o-meta,
  .o-comment-text {
    margin: 0;
  }
  .o-comment {
    display: grid;
    gap: var(--space-2);
    max-width: 40rem;
  }
  .o-actions {
    display: flex;
    gap: var(--space-2);
  }
  /* Six tabs fit one row of a 360 px phone with smaller words and less padding. Longer words (another language) still
     wrap rather than scroll out of sight. */
  @media (max-width: 767px) {
    .o-tabs {
      flex-wrap: wrap;
      gap: 0;
    }
    .o-tabs .k-tab {
      padding: 0 4px;
      font-size: 12px;
    }
  }
  .o-panel {
    margin-top: var(--space-4);
  }
  .o-masked {
    margin-left: var(--space-2);
  }
  .o-details {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: var(--space-1) var(--space-4);
  }
  .o-details dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
