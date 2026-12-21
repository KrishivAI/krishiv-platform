<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A file's versions still held, newest first: the one at the file's version is the file as it is (the volume may no
     longer hold it); any other can be put back, which adds a version and takes none away. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import {
    baseName,
    fileChanged,
    refusal,
    restoreVersion,
    versionsQuery,
    type FileVersionEntry,
  } from "./fileActions.ts";
  import type { FileEntry } from "./files.ts";
  import FilesDialog from "./FilesDialog.svelte";

  let {
    ws,
    vol,
    file,
    dateText,
    onrestored,
    onrefused,
    onclose,
  }: {
    ws: string;
    vol: string;
    file: FileEntry;
    dateText: (iso: string) => string;
    /** The version put back. */
    onrestored: (version: FileVersionEntry) => void;
    /** A refusal, with its error. The file may have changed, or a version gone, so the folder and this list are read again. */
    onrefused: (error: unknown) => Promise<void>;
    onclose: () => void;
  } = $props();

  let open = $state(true);
  let busy = $state(false);
  let error = $state<string | undefined>();
  const list = createInfiniteQuery(() => versionsQuery(ws, vol, file.path, "live"));
  const versions = $derived((list.data?.pages ?? []).flatMap((p) => p.versions));

  async function restore(v: FileVersionEntry) {
    busy = true;
    error = undefined;
    try {
      await restoreVersion(ws, vol, file, v.version);
      onrestored(v);
      open = false;
    } catch (e) {
      error = fileChanged(e) ? m.filesChanged() : refusal(e);
      await onrefused(e);
    } finally {
      busy = false;
    }
  }

  const by = (v: FileVersionEntry) =>
    v.written_by?.name ?? (v.kind === "outside" ? m.filesWrittenOutside() : m.filesWriterUnknown());
</script>

<FilesDialog bind:open title={m.filesVersionsOf({ name: baseName(file.path) })} {onclose}>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if list.isPending}
    <Loading />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if versions.length === 0}
    <p>{m.filesVersionsNone()}</p>
  {:else}
    <p>{m.filesVersionsBody()}</p>
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--cards" aria-label={m.filesVersions()}>
        <thead>
          <tr>
            <th scope="col">{m.filesVersionSaved()}</th><th scope="col">{m.filesVersionBy()}</th><th scope="col">
              {m.filesSize()}
            </th><th scope="col">{m.filesActions()}</th>
          </tr>
        </thead>
        <tbody>
          {#each versions as v (v.version)}
            <tr>
              <td class="lead">{dateText(v.committed_at)}</td>
              <td data-label={m.filesVersionBy()}>{by(v)}</td>
              <td data-label={m.filesSize()}>{v.size === undefined ? "–" : dataBytes(v.size, locale())}</td>
              <td>
                {#if v.version === file.version}
                  {m.filesVersionCurrent()}
                {:else}
                  <button
                    class="k-btn k-btn--sm"
                    type="button"
                    aria-label={m.filesRestoreVersionOf({ when: dateText(v.committed_at) })}
                    disabled={busy}
                    onclick={() => restore(v)}
                  >
                    {m.filesRestoreVersion()}
                  </button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More {list} label={m.filesMore()} />
  {/if}
</FilesDialog>
