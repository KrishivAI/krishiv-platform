<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A volume's Files tab on the files API's shapes: the files by folder
     (`?prefix=` in the address; in a long one, those whose name starts with `?starts=`),
     and up to 100 uploads at once, each planned, sent part by part to its own URL with
     no cookie, then completed; one can be stopped while it is sent, and a failed one was aborted and offers "Upload
     again". Each file downloads from a link asked for at its click (`read_file`); renaming, moving, deleting and
     restoring are `FileChanges`. On the volume's own page (`headed`) the head has the name and the upload button.
     Loaded only when it is shown, so the object page's chunk stays inside its budget. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { createInfiniteQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { updatedText } from "#lib/data/tables.ts";
  import { dataBytes } from "#lib/format.ts";
  import { tabFiles } from "#lib/i18n/gen/catalog.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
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
    headed = false,
  }: {
    ws: string;
    vol: string;
    name: string;
    /** The volume's dotted name, which Load data takes. */
    fullName: string;
    /** Whether the volume keeps versions of its files. */
    versioned: boolean;
    /** The page's head has the volume's name and its buttons, and calls `upload` and `deleted`. */
    headed?: boolean;
  } = $props();

  const client = useQueryClient();
  const phone = new MediaQuery("(max-width: 767px)");
  /** Whether the volume's name can stand in a path. */
  const copies = $derived(volumePath(fullName, "") !== undefined);
  const tablePage = (path: string) =>
    `/w/${encodeURIComponent(ws)}/catalog/__new-table?${new URLSearchParams({ volume: fullName, path }).toString()}`;
  let prefix = $state(cleanPrefix(shownUrl().searchParams.get("prefix")));
  /** Fewer entries than this are read at a glance. */
  const LONG = 10;
  /** What is typed, and what the server was asked for: a folder may hold more than the pages read so far. */
  let search = $state(shownUrl().searchParams.get("starts") ?? "");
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
      address(true);
    }, 250);
    return () => clearTimeout(wait);
  });

  let changes = $state<FileChanges>();

  // Back and Forward lead through the folders, and a link to the volume, as in the tree, to its root.
  $effect(() => {
    const { searchParams } = shownUrl();
    const next = cleanPrefix(searchParams.get("prefix"));
    if (next === untrack(() => prefix)) return;
    prefix = next;
    search = starts = searchParams.get("starts") ?? "";
  });

  /** The dialog that brings a deleted file back. */
  export const deleted = () => changes?.deleted();

  /** Opens a folder of the volume. */
  function open(next: string) {
    prefix = next;
    search = "";
    starts = "";
    address();
  }

  /** Puts the folder and the start of the names looked for in the address. A folder is a step to go back from; the
   * letters of a search are not. */
  function address(replace = false) {
    const url = new URL(shownUrl().href);
    for (const [key, value] of [
      ["prefix", prefix],
      ["starts", starts],
    ] as const) {
      if (value === "") url.searchParams.delete(key);
      else url.searchParams.set(key, value);
    }
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace, shallow: true });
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
    stop: AbortController;
  };
  let uploads = $state<Upload[]>([]);
  let tooMany = $state(false);
  let nextKey = 0;
  /** What a screen reader hears of the uploads: the end of each, not every part of it. */
  let ended = $state("");
  let wrap = $state<HTMLElement>();
  const drop = (key: number) => (uploads = uploads.filter((u) => u.key !== key));
  // A file that is in the list needs no second row.
  $effect(() => {
    const listed = new Set(level.files.map((f) => f.path));
    const over = uploads.filter((u) => u.state === "done" && listed.has(u.path));
    if (over.length > 0) uploads = uploads.filter((u) => !over.includes(u));
  });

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

  /** The row goes at once; what was stored of the file is given up behind it. */
  function stop(u: Upload) {
    u.stop.abort();
    drop(u.key);
    ended = m.filesStopped({ name: u.file.name });
    wrap?.focus();
  }

  async function send(u: Upload) {
    if (u.stop.signal.aborted) return;
    u.state = "checking";
    try {
      await uploadFile(u.ws, u.vol, u.path, u.file, {
        onCheck: (n) => {
          u.at = n === u.file.size ? 0 : n;
          if (n === u.file.size) u.state = "sending";
        },
        onProgress: (n) => (u.at = n),
        signal: u.stop.signal,
      });
      u.state = "done";
      ended = m.filesIsUploaded({ name: u.file.name });
      await client.invalidateQueries({ queryKey: keys.filesAll(u.ws, u.vol) });
    } catch (e) {
      if (e instanceof UploadFailed && e.step === "stopped") return;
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
    u.stop = new AbortController();
    queue = queue.then(() => send(u));
  }

  export function upload(files: File[]) {
    folders = false;
    add(files);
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
      stop: new AbortController(),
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
    upload(files);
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
    if (fetching !== undefined) return;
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

  const size = (n: number) => dataBytes(n, locale());
  function progress(u: Upload): string {
    if (u.state === "waiting") return m.filesWaiting();
    if (u.state === "done") return m.filesUploaded();
    if (u.state === "failed") return u.why ?? "";
    if (u.state === "sending") return m.filesUploading({ sent: size(u.at), size: size(u.file.size) });
    return m.filesChecking({ percent: u.file.size === 0 ? 100 : Math.floor((u.at / u.file.size) * 100) });
  }
  /** Once all of it is sent the server makes the file, and stopping would come too late. */
  const stoppable = (u: Upload) => u.state === "waiting" || u.state === "checking" || u.at < u.file.size;
  function about(f: { size: number; modified_at: string }): string {
    const at = updatedText(f.modified_at, Date.now(), locale());
    return at ? m.filesLine({ size: size(f.size), when: at }) : size(f.size);
  }
</script>

<div
  class="f-wrap"
  class:f-over={over}
  role="group"
  aria-label={tabFiles()}
  tabindex="-1"
  bind:this={wrap}
  ondragover={held}
  ondragleave={left}
  ondrop={dropped}
>
  {#if !headed || prefix !== ""}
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
      </nav>
      {#if !headed}
        <div class="f-actions">
          <button class="k-btn k-btn--sm k-btn--ghost" type="button" onclick={deleted}>{m.filesDeletedOpen()}</button>
          <label class="k-btn k-btn--sm k-btn--primary" title={m.filesDrop()}>
            {m.filesUpload()}
            <input class="f-input" type="file" multiple onchange={chosen} />
          </label>
        </div>
      {/if}
    </div>
  {/if}
  <span class="sr-only" role="status">{copied === undefined ? "" : m.filesPathCopied()}</span>
  <span class="sr-only" role="status">{ended}</span>
  {#if over}<p class="f-muted">{m.filesUploadTo({ folder: prefix === "" ? m.filesRoot() : prefix })}</p>{/if}
  {#if tooMany}<p role="alert">{m.filesTooMany({ max: MAX_FILES_AT_ONCE })}</p>{/if}
  {#if folders}<p role="alert">{m.filesNoFolders()}</p>{/if}

  <FileChanges bind:this={changes} {ws} {vol} {prefix} {versioned} files={level.files} {dateText} />

  {#if refused}<p role="alert">{m.filesPathNotCopied({ path: refused })}</p>{/if}
  {#if downloadError}<p role="alert">{downloadError}</p>{/if}

  {#if findable}<FilterRow label={m.filesFilter()} bind:search searchLabel={m.filesStarts()} />{/if}

  <div>
    {#if uploads.length > 0}
      <ul class="k-list f-uploads" aria-label={m.filesUploadsLabel()}>
        {#each uploads as u (u.key)}
          {@const label = u.path.startsWith(prefix) ? u.path.slice(prefix.length) : u.path}
          <ListRow
            icon={u.state === "failed" ? "err" : "file"}
            {...u.state === "failed" ? { tone: "err" as const } : {}}
            name={label}
            line={progress(u)}
          >
            {#snippet end()}
              {#if u.state === "failed"}
                <span class="sr-only" role="alert">{m.filesNotUploaded({ name: label })}</span>
                <button class="k-btn k-btn--sm" type="button" onclick={() => enqueue(u)}>{m.filesUploadAgain()}</button>
              {:else if u.state !== "done" && stoppable(u)}
                <button
                  class="k-btn k-btn--sm"
                  type="button"
                  aria-label={m.filesStopOf({ name: label })}
                  onclick={() => stop(u)}
                >
                  {m.filesStop()}
                </button>
              {/if}
            {/snippet}
          </ListRow>
        {/each}
      </ul>
    {/if}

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
      {#if uploads.length === 0}
        <Empty
          title={m.filesEmptyTitle()}
          body={phone.current ? m.filesEmptyBodyPhone() : m.filesEmptyBody()}
          heading={2}
          icon="folder"
        />
      {/if}
    {:else}
      <ul class="k-list f-files" aria-label={tabFiles()}>
        {#each level.folders as f (f)}
          <ListRow icon="folder" name={f} onselect={() => open(`${prefix}${f}/`)}>
            {#snippet end()}
              <MoreMenu name={f}>
                {#snippet items(close)}
                  {@render act(close, m.filesCopyPath(), () => void copyPath(`${prefix}${f}/`), copies)}
                  {@render act(close, m.filesRename(), () => changes?.move(`${prefix}${f}/`))}
                {/snippet}
              </MoreMenu>
            {/snippet}
          </ListRow>
        {/each}
        {#each level.files as f (f.file_id)}
          {@const name = f.path.slice(prefix.length)}
          <ListRow icon="file" {name} line={about(f)}>
            {#snippet end()}
              <div class="f-row">
                {#if TABLE_LOADS_SERVED && loadableName(name)}
                  <!-- eslint-disable svelte/no-navigation-without-resolve -- the page's address, built above -->
                  <a class="k-btn k-btn--sm" href={tablePage(f.path)} aria-label={m.filesToTableOf({ name })}>
                    {phone.current ? m.filesToTableShort() : m.filesToTable()}
                  </a>
                  <!-- eslint-enable svelte/no-navigation-without-resolve -->
                {/if}
                <MoreMenu {name}>
                  {#snippet items(close)}
                    {@render act(close, m.filesDownloadShort(), () => void download(f.path))}
                    {@render act(close, m.filesCopyPath(), () => void copyPath(f.path), copies)}
                    {@render act(close, m.filesRename(), () => changes?.move(f.path, f))}
                    {@render act(close, m.filesVersions(), () => changes?.versions(f))}
                    {@render act(close, m.filesDelete(), () => changes?.remove(f), true, "danger")}
                  {/snippet}
                </MoreMenu>
              </div>
            {/snippet}
          </ListRow>
        {/each}
      </ul>
      <More {list} label={m.filesMore()} />
    {/if}
  </div>
</div>

{#snippet act(close: () => void, label: string, run: () => void, shown = true, tone = "")}
  {#if shown}
    <button
      type="button"
      role="menuitem"
      class={tone}
      onclick={() => {
        close();
        run();
      }}
    >
      {label}
    </button>
  {/if}
{/snippet}

<style>
  .f-wrap {
    display: grid;
    gap: var(--space-3);
    align-content: start;
    /* Files may be dropped below a short list too. */
    min-height: 50dvh;
  }
  .f-wrap:focus {
    outline: none;
  }
  .f-wrap.f-over {
    outline: 2px dashed var(--focus);
    outline-offset: var(--space-2);
  }
  .f-bar,
  .f-crumbs,
  .f-actions,
  .f-row {
    display: flex;
    gap: var(--space-2);
    align-items: center;
  }
  .f-bar,
  .f-crumbs,
  .f-actions {
    flex-wrap: wrap;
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
  .f-uploads + .f-files {
    border-top: 0;
  }
  /* Why an upload failed is read whole. */
  .f-uploads :global(.line) {
    white-space: normal;
  }
  .f-muted {
    color: var(--muted);
  }
</style>
