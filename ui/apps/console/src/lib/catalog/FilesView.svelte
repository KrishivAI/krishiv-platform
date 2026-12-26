<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A volume's Files tab on the files API's shapes: the files by folder
     (`?prefix=` in the address; in a long one, those whose name starts with `?starts=`),
     and up to 100 uploads at once, each planned, sent part by part to its own URL with
     no cookie, then completed; a failed one was aborted and offers "Upload again". Each file downloads from a link
     asked for at its click (`read_file`); renaming, moving, deleting and restoring are `FileChanges`. Loaded only when
     the tab opens, so the object page's chunk stays inside its budget. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { untrack } from "svelte";
  import { createInfiniteQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import { tabFiles } from "#lib/i18n/gen/catalog.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { loadableName } from "./newtable.ts";
  import { TABLE_LOADS_SERVED } from "./served.ts";
  import {
    cleanPrefix,
    crumbs,
    DownloadFailed,
    downloadUrl,
    filesQuery,
    folderOf,
    levelOf,
    MAX_FILES_AT_ONCE,
    UploadFailed,
    uploadFile,
    volumePath,
  } from "./files.ts";
  import FileChanges from "./FileChanges.svelte";

  let {
    ws,
    vol,
    name,
    fullName,
    versioned,
    emptyBody,
  }: {
    ws: string;
    vol: string;
    name: string;
    /** The volume's dotted name, which Load data takes. */
    fullName: string;
    /** Whether the volume keeps versions of its files. */
    versioned: boolean;
    /** What a folder without files says, in place of the usual hint. */
    emptyBody?: string;
  } = $props();

  const client = useQueryClient();
  const tablePage = (path: string) =>
    `/w/${encodeURIComponent(ws)}/catalog/__new-table?${new URLSearchParams({ volume: fullName, path }).toString()}`;
  let prefix = $state(cleanPrefix(page.url.searchParams.get("prefix")));
  /** Fewer entries than this are read at a glance. */
  const LONG = 10;
  /** What is typed, and what the server was asked for: a folder may hold more than the pages read so far. */
  let search = $state(page.url.searchParams.get("starts") ?? "");
  let starts = $state(untrack(() => search));
  const list = createInfiniteQuery(() => ({
    ...filesQuery(ws, vol, prefix + starts),
    // The folder's rows stay while others of the same folder are read.
    placeholderData: (before, query) =>
      query?.queryKey[4] === vol && folderOf(query.queryKey[5]) === prefix ? before : undefined,
  }));
  const level = $derived(levelOf(list.data?.pages ?? [], prefix, search));
  const rows = $derived(level.folders.length + level.files.length);
  const filtered = $derived(search !== "" || starts !== "");
  const findable = $derived(filtered || list.isPlaceholderData || list.hasNextPage || rows >= LONG);
  $effect(() => {
    const next = search;
    if (next === untrack(() => starts)) return;
    const wait = setTimeout(() => {
      starts = next;
      address();
    }, 250);
    return () => clearTimeout(wait);
  });

  let changes = $state<FileChanges>();

  /** Opens a folder of the volume; the Files page opens the root again with it. */
  export function open(next: string) {
    prefix = next;
    search = "";
    starts = "";
    address();
  }

  /** Puts the folder and the start of the names looked for in the address. */
  function address() {
    const url = new URL(page.url.href);
    for (const [key, value] of [
      ["prefix", prefix],
      ["starts", starts],
    ] as const) {
      if (value === "") url.searchParams.delete(key);
      else url.searchParams.set(key, value);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }

  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const dateText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? when.format(t) : iso;
  };

  type Upload = {
    key: number;
    file: File;
    /** The volume and path it goes to, kept: it may end after the person has left the page. */
    ws: string;
    vol: string;
    path: string;
    /** Bytes checked, then bytes sent. */
    at: number;
    state: "waiting" | "checking" | "sending" | "done" | "failed";
    why?: string;
  };
  let uploads = $state<Upload[]>([]);
  let tooMany = $state(false);
  let nextKey = 0;

  function why(e: unknown): string {
    if (!(e instanceof UploadFailed)) return m.filesFailedPart();
    switch (e.step) {
      case "too_large":
        return m.filesFailedTooLarge();
      case "insecure":
        return m.filesFailedInsecure();
      case "start":
        return e.error instanceof ApiError ? e.error.message : m.filesFailedStart();
      case "part":
        return e.status === undefined ? m.filesFailedPart() : m.filesFailedPartStatus({ status: e.status });
      case "no_etag":
        return m.filesFailedNoEtag();
      default:
        return e.error instanceof ApiError ? e.error.message : m.filesFailedComplete();
    }
  }

  async function send(u: Upload) {
    u.state = "checking";
    try {
      await uploadFile(u.ws, u.vol, u.path, u.file, {
        onCheck: (n) => {
          u.at = n === u.file.size ? 0 : n;
          if (n === u.file.size) u.state = "sending";
        },
        onProgress: (n) => (u.at = n),
      });
      u.state = "done";
      await client.invalidateQueries({ queryKey: keys.filesAll(u.ws, u.vol) });
    } catch (e) {
      u.state = "failed";
      u.why = why(e);
    }
  }

  // One file at a time, over every choice and "Upload again", keeps the parts of each upload in order on a slow link.
  let queue: Promise<void> = Promise.resolve();
  function enqueue(u: Upload) {
    u.state = "waiting";
    u.at = 0;
    u.why = undefined;
    queue = queue.then(() => send(u));
  }

  function add(files: File[]) {
    tooMany = files.length > MAX_FILES_AT_ONCE;
    if (tooMany) return;
    const added = files.map((file) => ({
      key: nextKey++,
      file,
      ws,
      vol,
      path: prefix + file.name,
      at: 0,
      state: "waiting" as const,
    }));
    uploads = [...added, ...uploads];
    for (const a of added) {
      const u = uploads.find((x) => x.key === a.key);
      if (u) enqueue(u);
    }
  }

  function chosen(e: Event & { currentTarget: HTMLInputElement }) {
    const files = [...(e.currentTarget.files ?? [])];
    e.currentTarget.value = "";
    folders = false;
    add(files);
  }

  /** Files held over the list. A dragged link or text is not ours, and neither is what is held over an open dialog. */
  let over = $state(false);
  /** The last drop held a folder: only its files can be read by a browser, one by one, so folders are left out. */
  let folders = $state(false);
  const ours = (e: DragEvent) =>
    (e.dataTransfer?.types.includes("Files") ?? false) && !(e.target instanceof Element && e.target.closest("dialog"));
  function held(e: DragEvent) {
    if (!ours(e)) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    over = true;
  }
  function left(e: DragEvent & { currentTarget: HTMLElement }) {
    if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) over = false;
  }
  function dropped(e: DragEvent) {
    over = false;
    if (!ours(e)) return;
    e.preventDefault();
    const items = [...(e.dataTransfer?.items ?? [])].filter((i) => i.kind === "file");
    const files = items.filter((i) => !i.webkitGetAsEntry()?.isDirectory);
    folders = files.length < items.length;
    const read = files.map((i) => i.getAsFile()).filter((f) => f !== null);
    if (read.length > 0) add(read);
  }

  // One download at a time: the link is asked for at each click (it lasts at most 15 minutes) and followed in this
  // tab; the store answers it as an attachment, so the page stays. A 404 from it (the file was written meanwhile)
  // is the browser's: clicking again asks for a fresh link.
  let fetching = $state<string | undefined>();
  let downloadError = $state<string | undefined>();
  async function download(path: string) {
    fetching = path;
    downloadError = undefined;
    try {
      const a = document.createElement("a");
      a.href = await downloadUrl(ws, vol, path);
      a.rel = "noopener noreferrer";
      a.click();
    } catch (e) {
      if (e instanceof DownloadFailed && e.reason === "folder_store") downloadError = m.filesDownloadFolderStore();
      else if (e instanceof DownloadFailed && e.reason === "bad_url") downloadError = m.filesDownloadBadUrl();
      else {
        const inner = e instanceof DownloadFailed ? e.error : e;
        downloadError = m.filesDownloadFailed({ reason: inner instanceof Error ? inner.message : String(inner) });
      }
    } finally {
      fetching = undefined;
    }
  }

  /** The path copied last, for the tick and the words a screen reader says; `refused` when the browser did not allow it. */
  let copied = $state<string | undefined>();
  let refused = $state<string | undefined>();
  async function copyPath(path: string) {
    const text = volumePath(fullName, path);
    if (text === undefined) return;
    copied = refused = undefined;
    try {
      await navigator.clipboard.writeText(text);
      copied = text;
      setTimeout(() => copied === text && (copied = undefined), 2000);
    } catch {
      refused = text;
    }
  }

  const percent = (u: Upload) => (u.file.size === 0 ? 100 : Math.floor((u.at / u.file.size) * 100));
</script>

<div
  class="f-wrap"
  class:f-over={over}
  role="group"
  aria-label={tabFiles()}
  ondragover={held}
  ondragleave={left}
  ondrop={dropped}
>
  <div class="f-bar">
    <nav class="f-crumbs" aria-label={m.filesBreadcrumb()}>
      <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={() => open("")}>{name}</button>
      {#each crumbs(prefix) as c (c.prefix)}
        <span aria-hidden="true">/</span>
        <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={() => open(c.prefix)}>{c.name}</button>
      {/each}
      {#if volumePath(fullName, prefix) !== undefined}
        <button
          class="k-btn k-btn--sm k-btn--ghost"
          type="button"
          aria-label={m.filesCopyFolderPath()}
          title={m.filesCopyFolderPath()}
          onclick={() => copyPath(prefix)}
        >
          <Icon name={copied === undefined ? "copy" : "check"} small />
        </button>
      {/if}
      <span class="sr-only" role="status">{copied === undefined ? "" : m.filesPathCopied()}</span>
    </nav>
    <div class="f-actions">
      <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={() => changes?.deleted()}>
        {m.filesDeletedOpen()}
      </button>
      <label class="k-btn k-btn--sm k-btn--primary" title={m.filesDrop()}>
        {m.filesUpload()}
        <input class="f-input" type="file" multiple onchange={chosen} />
      </label>
    </div>
  </div>
  {#if over}<p class="f-muted">{m.filesUploadTo({ folder: prefix === "" ? m.filesRoot() : prefix })}</p>{/if}
  {#if tooMany}<p role="alert">{m.filesTooMany({ max: MAX_FILES_AT_ONCE })}</p>{/if}
  {#if folders}<p role="alert">{m.filesNoFolders()}</p>{/if}

  {#if uploads.length > 0}
    <ul class="f-uploads" aria-label={m.filesUploadsLabel()}>
      {#each uploads as u (u.key)}
        <li>
          <span class="f-path">{u.path}</span>
          {#if u.state === "waiting"}
            <span role="status">{m.filesWaiting()}</span>
          {:else if u.state === "checking"}
            <span role="status">{m.filesChecking({ percent: percent(u) })}</span>
          {:else if u.state === "sending"}
            <span role="status">{m.filesUploading({ percent: percent(u) })}</span>
          {:else if u.state === "done"}
            <span role="status">{m.filesUploaded()}</span>
          {:else}
            <span role="alert">{u.why}</span>
            <button class="k-btn k-btn--sm" type="button" onclick={() => enqueue(u)}>{m.filesUploadAgain()}</button>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}

  <FileChanges bind:this={changes} {ws} {vol} {prefix} {versioned} files={level.files} {dateText} />

  {#if refused}<p role="alert">{m.filesPathNotCopied({ path: refused })}</p>{/if}
  {#if downloadError}<p role="alert">{downloadError}</p>{/if}

  {#if findable}<FilterRow label={m.filesFilter()} bind:search searchLabel={m.filesStarts()} />{/if}

  {#if list.isPending || (rows === 0 && list.isPlaceholderData)}
    <Loading />
  {:else if list.isError && !list.isFetchNextPageError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if rows === 0 && filtered && !list.hasNextPage}
    <Empty title={m.filesNoMatch()} body={m.filesNoMatchBody()} icon="search">
      {#snippet actions()}
        <button class="k-btn" type="button" onclick={() => (search = "")}>{m.filesClear()}</button>
      {/snippet}
    </Empty>
  {:else if rows === 0 && !list.hasNextPage}
    <Empty title={m.filesEmptyTitle()} body={emptyBody ?? m.filesEmptyBody()} icon="db" />
  {:else}
    <div class="k-grid-wrap">
      <table class="k-grid k-grid--rows f-table" aria-label={tabFiles()}>
        <thead>
          <tr>
            <th scope="col">{m.filesName()}</th><th scope="col">{m.filesSize()}</th><th scope="col">
              {m.filesModified()}
            </th><th scope="col"><span class="sr-only">{m.filesActions()}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each level.folders as f (f)}
            <tr>
              <td class="lead">
                <button class="f-folder" type="button" onclick={() => open(`${prefix}${f}/`)}>{f}/</button>
              </td>
              <td class="f-muted">{m.filesFolder()}</td>
              <td></td>
              <td class="acts">
                <div class="f-row">
                  <MoreMenu name={f}>
                    {#snippet items(close)}
                      {#if volumePath(fullName, "") !== undefined}
                        <button
                          type="button"
                          role="menuitem"
                          onclick={() => {
                            close();
                            void copyPath(`${prefix}${f}/`);
                          }}
                        >
                          {m.filesCopyPath()}
                        </button>
                      {/if}
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          changes?.move(`${prefix}${f}/`);
                        }}
                      >
                        {m.filesRename()}
                      </button>
                    {/snippet}
                  </MoreMenu>
                </div>
              </td>
            </tr>
          {/each}
          {#each level.files as f (f.file_id)}
            {@const name = f.path.slice(prefix.length)}
            <tr>
              <td class="lead">{name}</td>
              <td>{dataBytes(f.size, locale())}</td>
              <td>{dateText(f.modified_at)}</td>
              <td class="acts">
                <div class="f-row">
                  <button
                    class="k-btn k-btn--sm k-btn--ghost"
                    type="button"
                    aria-label={m.filesDownload({ name })}
                    disabled={fetching !== undefined}
                    onclick={() => download(f.path)}
                  >
                    {m.filesDownloadShort()}
                  </button>
                  <MoreMenu {name}>
                    {#snippet items(close)}
                      {#if TABLE_LOADS_SERVED && loadableName(name)}
                        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page's address, built above -->
                        <a role="menuitem" href={tablePage(f.path)}>{m.filesToTable()}</a>
                      {/if}
                      {#if volumePath(fullName, "") !== undefined}
                        <button
                          type="button"
                          role="menuitem"
                          onclick={() => {
                            close();
                            void copyPath(f.path);
                          }}
                        >
                          {m.filesCopyPath()}
                        </button>
                      {/if}
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          changes?.move(f.path, f);
                        }}
                      >
                        {m.filesRename()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          changes?.versions(f);
                        }}
                      >
                        {m.filesVersions()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        class="danger"
                        onclick={() => {
                          close();
                          changes?.remove(f);
                        }}
                      >
                        {m.filesDelete()}
                      </button>
                    {/snippet}
                  </MoreMenu>
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <More {list} label={m.filesMore()} />
  {/if}
</div>

<style>
  .f-wrap {
    display: grid;
    gap: var(--space-3);
  }
  .f-over {
    outline: 2px dashed var(--focus);
    outline-offset: var(--space-2);
  }
  .f-bar,
  .f-crumbs,
  .f-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    align-items: center;
  }
  .f-actions {
    margin-left: auto;
  }
  .f-input {
    position: absolute;
    width: 1px;
    height: 1px;
    opacity: 0;
  }
  .f-actions label:focus-within {
    outline: 2px solid var(--focus, currentColor);
  }
  .f-uploads {
    display: grid;
    gap: var(--space-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .f-uploads li {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
    align-items: center;
  }
  .f-path {
    overflow-wrap: anywhere;
  }
  .f-muted {
    color: var(--muted);
  }
  .f-row {
    display: flex;
    align-items: center;
    justify-content: flex-end;
  }
  .f-folder {
    padding: 0;
    border: 0;
    background: none;
    color: var(--text);
    font: inherit;
    font-weight: 500;
    text-align: left;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .f-folder:hover {
    text-decoration: underline;
  }
  @media (max-width: 767px) {
    /* Download and the menu stand at the end of the row. */
    .f-table tbody tr {
      padding-right: 144px;
    }
    .f-folder {
      min-width: 40px;
      min-height: 40px;
    }
  }
</style>
