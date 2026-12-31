<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One version of a pipeline, read-only: its files, or what it changed against the version before. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import { lineDiff } from "#lib/jobs/diff.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { fileChanges, type FileChange } from "./model.ts";
  import { versionQuery } from "./queries.ts";
  import { stateText, stateTone } from "./text.ts";

  let { ws, pipeline, number, editable }: { ws: string; pipeline: string; number: number; editable: boolean } =
    $props();

  const uid = $props.id();
  let view = $state<"files" | "changes">("files");
  const valid = $derived(Number.isSafeInteger(number) && number > 0);
  const version = createQuery(() => ({ ...versionQuery(ws, pipeline, number), enabled: valid }));
  const before = createQuery(() => ({
    ...versionQuery(ws, pipeline, number - 1),
    enabled: valid && number > 1 && view === "changes",
  }));
  const missing = $derived(!valid || (version.error instanceof ApiError && version.error.status === 404));
  const comparing = $derived(view === "changes" && number > 1);

  const files = $derived(version.data?.files);
  let chosen = $state("");
  const file = $derived(files?.find((f) => f.path === chosen) ?? files?.[0]);
  const changes = $derived(files && before.data?.files ? fileChanges(before.data.files, files) : undefined);

  const back = $derived(`${resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline })}?tab=versions`);
  const kindText = (kind: FileChange["kind"]) =>
    kind === "added" ? m.fileAdded() : kind === "removed" ? m.fileRemoved() : m.fileChanged();
  const word = (kind: string) => (kind === "add" ? m.diffAdded() : kind === "del" ? m.diffRemoved() : "");
</script>

{#if missing}
  <Empty title={m.versionMissingTitle()} body={m.versionMissingBody()} icon="hist">
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page without its version -->
    {#snippet actions()}<a class="k-btn" href={back}>{m.versionBack()}</a>{/snippet}
  </Empty>
{:else}
  <div class="pv-head">
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page without its version -->
    <a class="k-btn k-btn--ghost" href={back}>{m.versionBack()}</a>
    <h2>{m.versionName({ number: String(number) })}</h2>
    {#if version.data}
      <span class={badgeClass(stateTone(version.data.state))}>{stateText(version.data.state)}</span>
    {/if}
    {#if files && editable}
      <a
        class="k-btn pv-edit"
        href="{resolve('/(app)/w/[ws]/pipelines/[pipeline]/edit', { ws, pipeline })}?from={number}"
      >
        {m.editFrom()}
      </a>
    {/if}
  </div>
  {#if version.isPending}
    <Loading lines={6} />
  {:else if version.isError}
    <ErrorState error={version.error} onRetry={() => void version.refetch()} />
  {:else if !files}
    <p>{m.versionNoFiles()}</p>
  {:else}
    <div class="pv-choice">
      {#if number > 1}
        <label for="{uid}-view">{m.versionView()}</label>
        <span class="k-select-wrap">
          <select id="{uid}-view" class="k-select" bind:value={view}>
            <option value="files">{m.versionViewFiles()}</option>
            <option value="changes">{m.versionCompare({ number: String(number - 1) })}</option>
          </select><Icon name="cd" small />
        </span>
      {/if}
      {#if !comparing && file}
        <label for="{uid}-file">{m.versionFileLabel()}</label>
        <span class="k-select-wrap">
          <select
            id="{uid}-file"
            class="k-select"
            value={file.path}
            onchange={(event) => (chosen = event.currentTarget.value)}
          >
            {#each files as f (f.path)}<option value={f.path}>{f.path}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      {/if}
    </div>
    {#if !comparing}
      {#if file}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="k-diff pv-text" tabindex="0" role="region" aria-label={file.path}>{file.content}</pre>
      {/if}
    {:else if before.isError}
      <ErrorState error={before.error} onRetry={() => void before.refetch()} />
    {:else if before.data && !before.data.files}
      <p>{m.versionNoFiles()}</p>
    {:else if !changes}
      <Loading lines={6} />
    {:else if changes.length === 0}
      <p>{m.versionNoChanges({ number: String(number - 1) })}</p>
    {:else}
      {#each changes as c (c.path)}
        <section class="pv-change">
          <h3><code>{c.path}</code> <span class="k-badge">{kindText(c.kind)}</span></h3>
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <pre
            class="k-diff"
            tabindex="0"
            role="region"
            aria-label={m.diffLabel({
              path: c.path,
            })}>{#each lineDiff(c.before === "" ? [] : c.before.split("\n"), c.after === "" ? [] : c.after.split("\n")) as l, i (i)}<span
                class={l.kind}
                >{#if word(l.kind)}<span class="sr-only">{word(l.kind)}: </span>{/if}{l.text}
</span>{/each}</pre>
        </section>
      {/each}
    {/if}
  {/if}
{/if}

<style>
  .pv-head,
  .pv-choice {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    margin-bottom: var(--space-4);
  }
  .pv-head h2 {
    font: var(--t-section);
  }
  .pv-edit {
    margin-inline-start: auto;
  }
  .pv-choice .k-select-wrap {
    max-width: 100%;
  }
  .pv-text {
    padding: 10px;
  }
  .pv-change {
    margin-bottom: var(--space-6);
  }
  .pv-change h3 {
    margin-bottom: var(--space-2);
    overflow-wrap: anywhere;
  }
  .k-diff .sr-only {
    display: inline;
    padding: 0;
  }
</style>
