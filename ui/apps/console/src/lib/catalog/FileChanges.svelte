<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Files tab's changes to what is there: its dialogs (rename or move, delete, versions, restore a deleted file)
     and the line that says what was done, with Undo after a delete. The tab opens them by the functions below. A
     refused change reads the folder again and goes on from the file as it is now, so a second try can succeed. -->
<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import DeletedFiles from "./DeletedFiles.svelte";
  import {
    baseName,
    deleteFile,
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
  let done = $state<{ text: string; undo?: { path: string; answer: DeleteAnswer } } | undefined>();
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

  function say(next: typeof done) {
    done = next;
    undoError = undefined;
  }

  /** One change at a time; a refusal stays in the dialog. */
  async function act(change: () => Promise<void>, refused: () => void) {
    if (busy) return;
    busy = true;
    error = undefined;
    try {
      await change();
      void refresh();
    } catch (e) {
      error = refusal(e);
      await refresh();
      refused();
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
        say({
          text: item.file
            ? m.filesMoved({ name: baseName(item.path), path: answer.file?.path ?? there })
            : m.filesMovedFolder({ count: answer.moved, path: there }),
        });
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
        say({ text: m.filesDeleted({ name: baseName(file.path) }), undo: { path: file.path, answer } });
      },
      () => {
        if (deleting === file) deleting = asNow(file);
      },
    );
  }

  async function undo({ path, answer }: { path: string; answer: DeleteAnswer }) {
    if (busy) return;
    busy = true;
    undoError = undefined;
    try {
      await undoDelete(ws, vol, path, answer);
      say({ text: m.filesBroughtBack({ path }) });
    } catch (e) {
      undoError = e instanceof NothingHeld ? m.filesNothingHeld({ name: baseName(path) }) : refusal(e);
    } finally {
      busy = false;
    }
    void refresh();
  }
</script>

{#if done}
  {@const back = done.undo}
  <div class="k-callout k-callout--plain" role="status">
    <Icon name="check" />
    <span>{done.text}</span>
    {#if back}
      <button class="k-btn k-btn--sm" type="button" disabled={busy} onclick={() => undo(back)}>{m.filesUndo()}</button>
    {/if}
  </div>
{/if}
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
      say({ text: m.filesRestored({ name: baseName(file.path), when: dateText(v.committed_at) }) });
      void refresh();
    }}
    onrefused={async () => {
      await refresh();
      if (versionsOf === file) versionsOf = asNow(file);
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
      say({ text: m.filesBroughtBack({ path }) });
      void refresh();
    }}
    onclose={() => (findDeleted = false)}
  />
{/if}
