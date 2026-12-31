<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A job page's tabs beside Runs: the steps, and the versions and the definition as code (closed;
     Copy and Download work from the page's own data). Loaded when one is first opened. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { definitionText, principalText, type Job } from "#lib/jobs/model.ts";
  import { jobVersionsQuery } from "#lib/jobs/queries.ts";
  import { longText, nameText } from "#lib/jobs/when.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { ws, name, job, tab, now }: { ws: string; name: string; job: Job; tab: "tasks" | "settings"; now: number } =
    $props();

  const loc = $derived(locale());
  const versions = createInfiniteQuery(() => jobVersionsQuery(ws, name, tab === "settings"));
  const time = (iso: string | null | undefined) => (iso ? nameText(iso, now, loc) : m.noValue());

  let copied = $state<"no" | "done" | "failed">("no");
  /** A for_each task's list, or the task value it is read from. */
  function itemsText(items: unknown): string {
    if (Array.isArray(items)) return items.join(", ");
    const { task, value } = items as { task: string; value: string };
    return `${task}: ${value}`;
  }

  async function copy(text: string) {
    copied = "no";
    try {
      await navigator.clipboard.writeText(text);
      copied = "done";
    } catch {
      // No clipboard (an insecure origin, a denied permission).
      copied = "failed";
    }
  }
  function download() {
    const url = URL.createObjectURL(new Blob([definitionText(job)], { type: "application/json" }));
    const a = document.createElement("a");
    a.href = url;
    a.download = `${job.name}.json`;
    a.click();
    URL.revokeObjectURL(url);
  }
</script>

{#if tab === "tasks"}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.tasksLabel()}>
    <table class="k-grid k-grid--rows">
      <thead>
        <tr>
          <th>{m.colTask()}</th>
          <th>{m.colKind()}</th>
          <th>{m.colAfter()}</th>
          <th>{m.colRetries()}</th>
          <th>{m.colTimeout()}</th>
        </tr>
      </thead>
      <tbody>
        {#each job.definition.tasks as t (t.key)}
          <tr>
            <td class="lead">
              <span class="jb-name">{t.key}</span>
              {#if t.kind === "python" && t.file}<span class="jb-quiet">{t.file}</span>{/if}
              {#if t.kind === "condition" && t.expression}<span class="jb-quiet mono">{t.expression}</span>{/if}
              {#if t.kind === "run_job" && t.job}<span class="jb-quiet mono">{t.job}</span>{/if}
              {#if t.kind === "for_each" && t.items}
                <span class="jb-quiet mono">{itemsText(t.items)}</span>
              {/if}
              {#if t.kind === "sql"}
                <span class="jb-quiet">{m.statementsLine({ count: t.statements?.length ?? 0 })}</span>
              {/if}
            </td>
            <td class="state">
              {t.kind === "sql"
                ? m.kindSql()
                : t.kind === "python"
                  ? m.kindPython()
                  : t.kind === "condition"
                    ? m.kindCondition()
                    : t.kind === "ingest"
                      ? m.kindIngest()
                      : t.kind === "run_job"
                        ? m.kindRunJob()
                        : t.kind === "for_each"
                          ? m.kindForEach()
                          : t.kind}
            </td>
            <td data-label={m.colAfter()}>
              {t.after?.length
                ? t.after.map((up) => (t.when?.[up] === undefined ? up : `${up} = ${t.when[up]}`)).join(", ")
                : m.noValue()}
            </td>
            <td data-label={m.colRetries()}>{t.retries ?? 0}</td>
            <td data-label={m.colTimeout()}>
              {t.timeout_seconds ? longText(t.timeout_seconds * 1000, loc) : m.noValue()}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <section class="jb-part" aria-labelledby="jb-versions">
    <h2 id="jb-versions">{m.tabVersions()}</h2>
    {#if versions.isPending}
      <Loading lines={3} />
    {:else if versions.isError}
      <ErrorState read error={versions.error} onRetry={() => versions.refetch()} />
    {:else if versions.data}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.versionsLabel()}>
        <table class="k-grid k-grid--rows">
          <thead>
            <tr><th>{m.colVersion()}</th><th>{m.colCreated()}</th><th>{m.colBy()}</th></tr>
          </thead>
          <tbody>
            {#each versions.data.pages.flatMap((p) => p.items) as v (v.number)}
              <tr>
                <td class="lead">
                  {v.number}
                  {#if v.number === job.current_version}<span class="k-badge">{m.current()}</span>{/if}
                </td>
                <td data-label={m.colCreated()}>{time(v.created_at)}</td>
                <td data-label={m.colBy()}>{principalText(v.created_by)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if versions.hasNextPage}
          <div class="k-grid-foot">
            <button
              class="k-btn k-btn--sm"
              disabled={versions.isFetchingNextPage}
              onclick={() => versions.fetchNextPage()}
            >
              {m.showMore()}
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </section>
  <details class="jb-definition">
    <summary>{m.tabCode()}</summary>
    <div class="jb-code-actions">
      <button class="k-btn k-btn--sm" onclick={() => copy(definitionText(job))}>
        {copied === "done" ? m.copied() : m.copy()}
      </button>
      <button class="k-btn k-btn--sm" onclick={() => download()}>{m.download()}</button>
      <span role="status">{copied === "failed" ? m.copyFailed() : ""}</span>
    </div>
    <pre class="jb-code" aria-label={m.codeLabel()}>{definitionText(job)}</pre>
  </details>
{/if}
