<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Restore a deleted file": the files API lists deleted files by path, not by folder, so the person names the path
     and each file deleted there can be brought back with its newest version that is still held. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import { bringBack, refusal, versionsQuery, type DeletedFile } from "./fileActions.ts";
  import FilesDialog from "./FilesDialog.svelte";

  let {
    ws,
    vol,
    prefix,
    at,
    dateText,
    onrestored,
    onclose,
  }: {
    ws: string;
    vol: string;
    /** The open folder, which the path starts with. */
    prefix: string;
    /** A path to look at once, without asking for one. */
    at?: string;
    dateText: (iso: string) => string;
    onrestored: (path: string) => void;
    onclose: () => void;
  } = $props();

  let open = $state(true);
  // where the typing starts; the dialog is made anew each time it opens
  // svelte-ignore state_referenced_locally
  let typed = $state(at ?? prefix);
  // svelte-ignore state_referenced_locally
  let asked = $state(at ?? "");
  let busy = $state(false);
  let error = $state<string | undefined>();
  const id = $props.id();
  const path = $derived(typed.replace(/^\/+/, ""));
  const list = createInfiniteQuery(() => ({ ...versionsQuery(ws, vol, asked, "deleted"), enabled: asked !== "" }));
  const gone = $derived((list.data?.pages ?? []).flatMap((p) => p.deleted ?? []));

  async function back(d: DeletedFile) {
    busy = true;
    error = undefined;
    const at = asked;
    try {
      await bringBack(ws, vol, at, d);
      onrestored(at);
      open = false;
    } catch (e) {
      error = refusal(e);
      void list.refetch();
    } finally {
      busy = false;
    }
  }
</script>

<FilesDialog bind:open title={m.filesDeletedTitle()} {onclose}>
  <form
    class="stack"
    onsubmit={(e) => {
      e.preventDefault();
      error = undefined;
      if (path === asked) void list.refetch();
      else asked = path;
    }}
  >
    <div class="k-field">
      <label for="{id}-p">{m.filesDeletedPath()}</label>
      <input id="{id}-p" class="k-input mono" bind:value={typed} autocomplete="off" spellcheck="false" />
    </div>
    <div>
      <button class="k-btn" disabled={path === "" || path.endsWith("/") || busy}>{m.filesDeletedFind()}</button>
    </div>
  </form>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if asked !== ""}
    {#if list.isPending}
      <Loading />
    {:else if list.isError && !list.isFetchNextPageError}
      <ErrorState read error={list.error} onRetry={() => list.refetch()} />
    {:else if gone.length === 0}
      <p role="status">{m.filesDeletedNone({ path: asked })}</p>
    {:else}
      <div class="k-grid-wrap">
        <table class="k-grid k-grid--cards" aria-label={m.filesDeletedList({ path: asked })}>
          <thead>
            <tr>
              <th scope="col">{m.filesDeletedAt()}</th><th scope="col">{m.filesSize()}</th><th scope="col">
                {m.filesActions()}
              </th>
            </tr>
          </thead>
          <tbody>
            {#each gone as d (`${d.file_id} ${d.version}`)}
              {@const size = d.versions[0]?.size}
              <tr>
                <td class="lead">{dateText(d.deleted_at)}</td>
                <td data-label={m.filesSize()}>{size === undefined ? "–" : dataBytes(size, locale())}</td>
                <td>
                  {#if d.versions.length === 0}
                    {m.filesDeletedGone()}
                  {:else}
                    <button
                      class="k-btn k-btn--sm"
                      type="button"
                      aria-label={m.filesBringBackOf({ when: dateText(d.deleted_at) })}
                      disabled={busy}
                      onclick={() => back(d)}
                    >
                      {m.filesBringBack()}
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
  {/if}
</FilesDialog>
