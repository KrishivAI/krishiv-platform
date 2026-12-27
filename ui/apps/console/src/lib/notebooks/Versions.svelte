<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The notebook's kept versions: newest first, who wrote each and when, its kind
     and size. The newest is the current one; any other opens read-only on the page ("Open"), where it can be
     restored. A version written outside the platform names no person. -->
<script lang="ts">
  import { onMount } from "svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { listVersions, type FileVersion } from "#lib/notebooks/calls.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    vol,
    path,
    onOpen,
    onClose,
  }: {
    ws: string;
    vol: string;
    path: string;
    onOpen: (v: FileVersion) => void;
    onClose: () => void;
  } = $props();

  let versions = $state<FileVersion[]>([]);
  let next = $state<string>();
  let loading = $state(true);
  let error = $state<unknown>();

  async function load(more = false): Promise<void> {
    loading = true;
    error = undefined;
    try {
      const page = await listVersions(ws, vol, path, more ? next : undefined);
      versions = more ? [...versions, ...page.versions] : page.versions;
      next = page.next;
    } catch (e) {
      error = e;
    } finally {
      loading = false;
    }
  }

  /** Reads the list again (a version turned out to be gone). */
  export function refresh(): void {
    void load();
  }

  onMount(() => void load());

  const when = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );
</script>

<section class="k-panel k-panel--flush nb-versions" aria-labelledby="nb-versions-h">
  <div class="k-panel-head">
    <h2 id="nb-versions-h">{m.versionsTitle()}</h2>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm" aria-label={m.versionsClose()} onclick={onClose}>
      <Icon name="x" small />
    </button>
  </div>
  {#if loading && versions.length === 0}
    <div class="k-panel-body k-panel-body--text"><Loading lines={3} /></div>
  {:else if error !== undefined && versions.length === 0}
    <div class="k-panel-body k-panel-body--text">
      <ErrorState read title={m.versionsFailed()} {error} onRetry={() => void load()} />
    </div>
  {:else if versions.length <= 1}
    <p class="k-panel-body k-panel-body--text nb-quiet">{m.versionsNone()}</p>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.versionsTitle()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th scope="col">{m.versionWhen()}</th>
            <th scope="col">{m.versionBy()}</th>
            <th scope="col">{m.versionKind()}</th>
            <th scope="col">{m.versionSize()}</th>
            <th scope="col"><span class="sr-only">{m.versionOpen()}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each versions as v, i (v.version)}
            <tr>
              <td class="lead">{when(v.committed_at)}</td>
              <td data-label={m.versionBy()}>
                {v.written_by?.name ?? (v.kind === "outside" ? m.outsideWriter() : m.unknownWriter())}
              </td>
              <td data-label={m.versionKind()}>
                {v.kind === "save" ? m.kindSave() : v.kind === "outside" ? m.kindOutside() : v.kind}
              </td>
              <td data-label={m.versionSize()}>{v.size === undefined ? "" : dataBytes(v.size, locale())}</td>
              <td class="nb-version-act">
                {#if i === 0}
                  <span class="k-badge k-badge--nodot">{m.versionCurrent()}</span>
                {:else}
                  <button
                    type="button"
                    class="k-btn k-btn--sm"
                    aria-label={m.versionOpenLabel({ time: when(v.committed_at) })}
                    onclick={() => onOpen(v)}
                  >
                    {m.versionOpen()}
                  </button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if error !== undefined}
      <p class="k-panel-body k-panel-body--text" role="alert">{m.versionsFailed()}</p>
    {/if}
    {#if next}
      <p class="k-panel-body k-panel-body--text">
        <button type="button" class="k-btn k-btn--sm" disabled={loading} onclick={() => void load(true)}>
          {m.versionsMore()}
        </button>
      </p>
    {/if}
  {/if}
</section>
