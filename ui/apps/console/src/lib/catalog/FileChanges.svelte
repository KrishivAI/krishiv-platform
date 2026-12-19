<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Files tab's changes to what is there: its dialogs (rename or move, delete, versions, restore a deleted file)
     and the lines that say what was done, with Undo after a delete. The tab opens them by the functions below. A
     refused change reads the folder again. When the refusal says that the file changed, the dialog shows the file as
     it is now and a second try names that version; after any other error it still names the one the person saw. -->
<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import DeletedFiles from "./DeletedFiles.svelte";
  import {
    baseName,
    deleteFile,
    fileChanged,
    moveFile,
    moveTarget,
    NothingHeld,
    refusal,
    undoDelete,
    type DeleteAnswer,
  } from "./fileActions.ts";
  import type { FileEntry } from "./files.ts";
  import FileVersions from "./FileVersions.svelte";

  let {
    ws,
    vol,
    prefix,
    files,
    dateText,
  }: {
    ws: string;
    vol: string;
    /** The open folder. */
    prefix: string;
    /** The open folder's files as last read. */
    files: readonly FileEntry[];
    dateText: (iso: string) => string;
  } = $props();

  const client = useQueryClient();
  const id = $props.id();

  let busy = $state(false);
  let error = $state<string | undefined>();
  let done = $state<string | undefined>();
  /** The deletes that can be undone here, the newest first; "Restore a deleted file" finds the others. */
  type Deleted = { path: string; answer: DeleteAnswer };
  const MAX_UNDO = 5;
  let undos = $state.raw<readonly Deleted[]>([]);
  let undoError = $state<string | undefined>();

  /** What is being moved: a file, or a folder (its path ends in `/`). */
  let moving = $state<{ path: string; file?: FileEntry } | undefined>();
  let moveOpen = $state(false);
  let to = $state("");
  const target = $derived(moving && moveTarget(moving.path, to));

  let deleting = $state<FileEntry | undefined>();
  let deleteOpen = $state(false);

  let versionsOf = $state<FileEntry | undefined>();
  let findDeleted = $state(false);

  export function move(path: string, file?: FileEntry) {
    moving = { path, file };
    to = path;
    error = undefined;
    moveOpen = true;
  }
  export function remove(file: FileEntry) {
    deleting = file;
    error = undefined;
    deleteOpen = true;
  }
  export function versions(file: FileEntry) {
    versionsOf = file;
  }
  export function deleted() {
    findDeleted = true;
  }

  const refresh = () => client.invalidateQueries({ queryKey: keys.filesAll(ws, vol) });
  /** The file as the folder has it now; as it was when it is no longer there. */
  const asNow = (file: FileEntry) => files.find((f) => f.file_id === file.file_id) ?? file;

  const sizeAndTime = (file: FileEntry) =>
    m.filesAsItIs({ size: dataBytes(file.size, locale()), when: dateText(file.modified_at) });

  function say(next: string | undefined) {
    done = next;
    undoError = undefined;
  }

  // What was done in one folder is not said in another.
  $effect(() => {
    void prefix;
    untrack(() => {
      say(undefined);
      undos = [];
    });
  });

  /** One change at a time; a refusal stays in the dialog. `changed`: it was refused because the file changed. */
  async function act(change: () => Promise<void>, changed: () => void) {
    if (busy) return;
    busy = true;
    error = undefined;
    try {
      await change();
      void refresh();
    } catch (e) {
      error = refusal(e);
      await refresh();
      if (fileChanged(e)) changed();
    } finally {
      busy = false;
    }
  }

  function confirmMove() {
    const item = moving;
    const there = target;
    if (item === undefined || there === undefined) return;
    void act(
      async () => {
        const answer = await moveFile(ws, vol, item.path, there, item.file?.version);
        moveOpen = false;
        say(
          item.file
            ? m.filesMoved({ name: baseName(item.path), path: answer.file?.path ?? there })
            : m.filesMovedFolder({ count: answer.moved, path: there }),
        );
      },
      () => {
        if (moving === item && item.file) moving = { path: item.path, file: asNow(item.file) };
      },
    );
  }

  function confirmDelete() {
    const file = deleting;
    if (file === undefined) return;
    void act(
      async () => {
        const answer = await deleteFile(ws, vol, file);
        deleteOpen = false;
        say(undefined);
        undos = [{ path: file.path, answer }, ...undos].slice(0, MAX_UNDO);
      },
      () => {
        if (deleting === file) deleting = asNow(file);
      },
    );
  }

  async function undo(gone: Deleted) {
    const { path, answer } = gone;
    if (busy) return;
    busy = true;
    undoError = undefined;
    try {
      await undoDelete(ws, vol, path, answer);
      undos = undos.filter((u) => u !== gone);
      say(m.filesBroughtBack({ path }));
    } catch (e) {
      undoError = e instanceof NothingHeld ? m.filesNothingHeld({ name: baseName(path) }) : refusal(e);
    } finally {
      busy = false;
    }
    void refresh();
  }
</script>

{#if done}
  <div class="k-callout k-callout--plain" role="status">
    <Icon name="check" />
    <span>{done}</span>
  </div>
{/if}
{#each undos as gone (gone.answer)}
  <div class="k-callout k-callout--plain" role="status">
    <Icon name="check" />
    <span id="{id}-{gone.answer.version}">{m.filesDeleted({ name: baseName(gone.path) })}</span>
    <button
      class="k-btn k-btn--sm"
      type="button"
      aria-describedby="{id}-{gone.answer.version}"
      disabled={busy}
      onclick={() => undo(gone)}
    >
      {m.filesUndo()}
    </button>
  </div>
{/each}
{#if undoError}<p role="alert">{undoError}</p>{/if}

{#if moving}
  {@const name = baseName(moving.path)}
  <Confirm
    bind:open={moveOpen}
    title={m.filesMoveTitle({ name })}
    action={m.filesMove()}
    busy={busy || target === undefined}
    onconfirm={confirmMove}
  >
    <div class="k-field">
      <label for="{id}-to">{m.filesMoveTo()}</label>
      <input id="{id}-to" class="k-input mono" bind:value={to} autocomplete="off" spellcheck="false" />
    </div>
    {#if moving.file}<p>{sizeAndTime(moving.file)}</p>{/if}
    <p>{moving.file ? m.filesMoveBody() : m.filesMoveFolderBody()}</p>
    {#if error}<p role="alert">{error}</p>{/if}
  </Confirm>
{/if}

{#if deleting}
  <Confirm
    bind:open={deleteOpen}
    title={m.filesDeleteTitle({ name: baseName(deleting.path) })}
    action={m.filesDelete()}
    danger
    {busy}
    onconfirm={confirmDelete}
  >
    <p>{sizeAndTime(deleting)}</p>
    <p>{m.filesDeleteBody()}</p>
    {#if error}<p role="alert">{error}</p>{/if}
  </Confirm>
{/if}

{#if versionsOf}
  {@const file = versionsOf}
  <FileVersions
    {ws}
    {vol}
    {file}
    {dateText}
    onrestored={(v) => {
      say(m.filesRestored({ name: baseName(file.path), when: dateText(v.committed_at) }));
      void refresh();
    }}
    onrefused={async (e) => {
      await refresh();
      if (fileChanged(e) && versionsOf === file) versionsOf = asNow(file);
    }}
    onclose={() => (versionsOf = undefined)}
  />
{/if}

{#if findDeleted}
  <DeletedFiles
    {ws}
    {vol}
    {prefix}
    {dateText}
    onrestored={(path) => {
      say(m.filesBroughtBack({ path }));
      void refresh();
    }}
    onclose={() => (findDeleted = false)}
  />
{/if}
