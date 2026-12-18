<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An object's page under the lookup (U1.2): read by id, its comment changed on
     the version shown (If-Match; a 412 is "Changed since you opened it"), and the tabs Files (volumes; FilesView, its own chunk), Columns, Details and History.
     Sample (SampleView) runs on the person's compute; Grants (GrantsView, its own chunk) lists and changes the object's
     grants. The tab is kept in the address (`?tab=`). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as s from "#lib/i18n/gen/states.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { keys } from "#lib/query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { commitsQuery, detailRows, HAS_COLUMNS, nameParts, SAMPLED, setComment, type CommitItem } from "./objects.ts";
  import SampleView from "./SampleView.svelte";
  import { objectQuery } from "./queries.ts";

  let { ws, id }: { ws: string; id: string } = $props();

  const client = useQueryClient();
  const object = createQuery(() => ({ ...objectQuery(ws, id), retry: false }));
  const o = $derived(object.data);
  const isTable = $derived(o?.kind === "table");

  type Tab = "files" | "columns" | "sample" | "details" | "history" | "grants";
  const ALL: readonly Tab[] = ["files", "columns", "sample", "details", "history", "grants"];
  const TABS = $derived(
    ALL.filter((t) =>
      t === "files"
        ? o?.kind === "volume"
        : t === "columns"
          ? HAS_COLUMNS.includes(o?.kind ?? "")
          : t === "sample"
            ? SAMPLED.includes(o?.kind ?? "")
            : t !== "history" || isTable,
    ),
  );
  const fromUrl = page.url.searchParams.get("tab") as Tab | null;
  let chosen = $state<Tab | undefined>(fromUrl && ALL.includes(fromUrl) ? fromUrl : undefined);
  const tab = $derived<Tab>(chosen && TABS.includes(chosen) ? chosen : (TABS[0] ?? "details"));
  const label: Record<Tab, () => string> = {
    files: m.tabFiles,
    columns: m.tabColumns,
    sample: m.tabSample,
    details: m.tabDetails,
    history: m.tabHistory,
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

  const details = $derived(detailRows(o?.details ?? {}, (n) => dataBytes(n, locale())));

  const commits = createInfiniteQuery(() => ({ ...commitsQuery(ws, id), enabled: isTable && tab === "history" }));
  const commitItems = $derived(commits.data?.pages.flatMap((p) => p.items) ?? []);

  let restoreOpen = $state(false);
  let restoring = $state<CommitItem | undefined>();
  let copied = $state(false);
  function askRestore(c: CommitItem) {
    restoring = c;
    copied = false;
    restoreOpen = true;
  }
  async function copyRestore() {
    if (!restoring?.restore_statement) return;
    try {
      await navigator.clipboard.writeText(restoring.restore_statement);
      restoreOpen = false;
      copied = true;
    } catch {
      // No clipboard (permission or an insecure page): the dialog stays open with the statement to select.
    }
  }
</script>

{#if object.isPending}
  <Loading />
{:else if object.isError}
  <ErrorState read error={object.error} title={m.objectNotFound()} onRetry={() => object.refetch()} />
{:else if o}
  <div class="o-head">
    <p class="o-meta">{m.objectMeta({ kind: o.kind, owner: o.owner, when: dateText(o.updated_at) })}</p>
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
      {#await import("./FilesView.svelte")}
        <Loading />
      {:then { default: FilesView }}
        <FilesView {ws} vol={o.id} name={o.name} fullName={o.full_name} />
      {/await}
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
      {#if copied}<p role="status">{m.restoreCopied()}</p>{/if}
      {#if commits.isPending}
        <Loading />
      {:else if commits.isError}
        <ErrorState read error={commits.error} onRetry={() => commits.refetch()} />
      {:else if commitItems.length === 0}
        <Empty title={m.historyNone()} body="" icon="db" />
      {:else}
        <ol class="o-history" aria-label={m.tabHistory()}>
          {#each commitItems as c (c.id)}
            <li>
              <span>{dateText(c.committed_at)}</span>
              <span>{m.historyLine({ operation: c.operation ?? "commit", who: c.committed_by })}</span>
              <span>
                {c.snapshot_id == null ? m.historyNoSnapshot() : m.historySnapshot({ id: c.snapshot_id })}
              </span>
              {#if c.restore_statement}
                <button class="k-btn k-btn--sm" type="button" onclick={() => askRestore(c)}>{m.restore()}</button>
              {/if}
            </li>
          {/each}
        </ol>
        {#if commits.hasNextPage}
          <button class="k-btn k-btn--ghost" type="button" onclick={() => commits.fetchNextPage()}>
            {m.historyMore()}
          </button>
        {/if}
      {/if}
    {:else if tab === "sample"}
      <SampleView {ws} parts={nameParts(o.full_name)} />
    {:else}
      {#await import("./GrantsView.svelte")}
        <Loading />
      {:then { default: GrantsView }}
        <GrantsView {ws} object="{o.kind}/{o.id}" />
      {/await}
    {/if}
  </div>

  <Confirm
    bind:open={restoreOpen}
    title={m.restoreTitle({ name: o.full_name, id: restoring?.snapshot_id ?? "" })}
    action={m.restoreCopy()}
    onconfirm={copyRestore}
  >
    <p>{m.restoreBody()}</p>
    <pre class="o-statement"><code>{restoring?.restore_statement ?? ""}</code></pre>
  </Confirm>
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
  @media (max-width: 767px) {
    .o-tabs {
      flex-wrap: wrap;
    }
  }
  .o-panel {
    margin-top: var(--space-4);
  }
  /* Five tabs do not fit a phone: they wrap to a second row instead of scrolling out of sight (as a compute's). */
  @media (max-width: 767px) {
    .o-tabs {
      flex-wrap: wrap;
    }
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
  .o-history {
    display: grid;
    gap: var(--space-2);
    padding: 0;
    list-style: none;
  }
  .o-history li {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    align-items: center;
  }
  .o-statement {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
