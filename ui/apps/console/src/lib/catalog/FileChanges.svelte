<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Files tab's changes to what is there: its dialogs (rename or move, versions, restore a deleted file) and
     the lines that say what was done. A delete asks nothing: its line has an Undo, which stays until the folder is
     left. In a volume that keeps no versions it cannot be undone, so there it asks first. The tab opens them by the functions below. A refused change reads the folder again. When the refusal says that the file changed, the dialog shows the file as
     it is now and a second try names that version; after any other error it still names the one the person saw. -->
<script lang="ts">
  import { SvelteSet } from "svelte/reactivity";
  import { useQueryClient } from "@tanstack/svelte-query";
  import { tick, untrack } from "svelte";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/files.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "./keys.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import DeletedFiles from "./DeletedFiles.svelte";
  import {
    baseName,
    deleteFile,
    fileChanged,
    isRefusal,
    moveFile,
    moveFolder,
    MoveStopped,
    moveTarget,
    NothingHeld,
    pathProblem,
    pathTaken,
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
    versioned,
    files,
    dateText,
  }: {
    ws: string;
    vol: string;
    /** The open folder. */
    prefix: string;
    /** Whether the volume keeps versions, so that a delete can be undone. */
    versioned: boolean;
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
  /** The delete being undone. */
  let undoing = $state.raw<Deleted | undefined>();
  /** What went wrong outside a dialog, and the path whose deleted versions may help. */
  let problem = $state.raw<{ text: string; at?: string } | undefined>();

  /** What is being moved: a file, or a folder (its path ends in `/`). */
  let moving = $state<{ path: string; file?: FileEntry } | undefined>();
  let moveOpen = $state(false);
  let to = $state("");
  const target = $derived(moving && moveTarget(moving.path, to));
  /** The server refused the path itself. */
  let pathRefused = $state(false);
  /** A folder's move stopped at a file that changed: the same move again. */
  let again = $state(false);
  let movedSoFar = $state(0);
  const pathError = $derived.by(() => {
    switch (target === undefined ? undefined : pathProblem(target)) {
      case "empty":
        return m.filesPathEmpty();
      case "dots":
        return m.filesPathDots();
      case "characters":
        return m.filesPathCharacters();
      case "reserved":
        return m.filesPathReserved();
      case "long":
        return m.filesPathLong();
      default:
        return undefined;
    }
  });

  /** The files whose delete is on its way. */
  const deleting = new SvelteSet<string>();
  /** The file whose delete is asked about: its volume keeps no versions. */
  let asking = $state.raw<FileEntry | undefined>();
  let askOpen = $state(false);

  let versionsOf = $state<FileEntry | undefined>();
  /** "Restore a deleted file" is open, at a path to look at when one is known. */
  let findDeleted = $state<{ at?: string } | undefined>();

  export function move(path: string, file?: FileEntry) {
    moving = { path, file };
    to = path;
    error = undefined;
    pathRefused = false;
    again = false;
    movedSoFar = 0;
    moveOpen = true;
  }
  export function versions(file: FileEntry) {
    versionsOf = file;
  }
  export function deleted() {
    findDeleted = {};
  }

  const refresh = () => client.invalidateQueries({ queryKey: keys.filesAll(ws, vol) });
  /** The file as the folder has it now; as it was when it is no longer there. */
  const asNow = (file: FileEntry) => files.find((f) => f.file_id === file.file_id) ?? file;

  const sizeAndTime = (file: FileEntry) =>
    m.filesAsItIs({ size: dataBytes(file.size, locale()), when: dateText(file.modified_at) });

  function say(next: string | undefined) {
    done = next;
    problem = undefined;
  }

  // What was done in one folder is not said in another.
  $effect(() => {
    void prefix;
    untrack(() => {
      say(undefined);
      undos = [];
    });
  });

  async function confirmMove() {
    const item = moving;
    const there = target;
    if (busy || item === undefined || there === undefined || pathError !== undefined) return;
    const shown = () => moveOpen && moving === item;
    busy = true;
    error = undefined;
    pathRefused = false;
    again = false;
    movedSoFar = 0;
    try {
      if (item.file) {
        const answer = await moveFile(ws, vol, item.path, there, item.file.version);
        say(m.filesMoved({ name: baseName(item.path), path: answer.file?.path ?? there }));
      } else {
        const count = await moveFolder(ws, vol, item.path, there, (n) => (movedSoFar = n), shown);
        say(m.filesMovedFolder({ count, path: there }));
      }
      if (moving === item) moveOpen = false;
      void refresh();
    } catch (e) {
      const stopped = e instanceof MoveStopped ? e : undefined;
      const why = stopped ? stopped.cause : e;
      if (stopped && why === undefined) {
        // The dialog was closed between two calls of a large folder's move.
        say(m.filesMovedPart({ count: stopped.moved, path: there }));
        void refresh();
        return;
      }
      const text = stopped ? m.filesMoveStopped({ count: stopped.moved, reason: refusal(why) }) : refusal(why);
      error = text;
      await refresh();
      if (!shown()) {
        // Closed, or open for something else: the refusal is said on the page.
        error = undefined;
        problem = { text };
        return;
      }
      pathRefused = isRefusal(why, "KRISHIV_FILE_PATH_INVALID", "KRISHIV_NAME_RESERVED");
      if (!fileChanged(why)) return;
      if (item.file === undefined) {
        // At a path where another file is, the same move would stop again.
        again = !pathTaken(why);
      } else {
        // The same refusal says that another file is at the new path; then this one is as it was.
        const now = asNow(item.file);
        if (now.version !== item.file.version) error = m.filesChanged();
        moving = { path: item.path, file: now };
      }
    } finally {
      busy = false;
    }
  }

  /** Deletes at once when the volume keeps versions; the line that says so has the Undo. Asks first when it does not. */
  export function remove(file: FileEntry) {
    if (versioned) return confirmRemove(file);
    asking = file;
    askOpen = true;
  }

  /** Deletes the file if it is still the one its row shows. */
  async function confirmRemove(file: FileEntry) {
    askOpen = false;
    if (deleting.has(file.file_id)) return;
    deleting.add(file.file_id);
    const folder = prefix;
    const from = document.activeElement;
    try {
      const answer = await deleteFile(ws, vol, file);
      // Answered after the folder was left: its lines went with it.
      if (prefix === folder) {
        if (versioned) {
          say(undefined);
          undos = [{ path: file.path, answer }, ...undos].slice(0, MAX_UNDO);
          await tick();
          // The row and its button go; the focus goes to the Undo unless the person has moved on.
          if (document.activeElement === from) document.getElementById(`${id}-undo-${answer.version}`)?.focus();
        } else say(m.filesDeleted({ name: baseName(file.path) }));
      }
    } catch (e) {
      const name = baseName(file.path);
      say(undefined);
      problem = {
        text: fileChanged(e) ? m.filesDeleteChanged({ name }) : m.filesDeleteFailed({ name, reason: refusal(e) }),
      };
    } finally {
      deleting.delete(file.file_id);
    }
    void refresh();
  }

  async function undo(gone: Deleted) {
    const { path, answer } = gone;
    if (busy) return;
    busy = true;
    undoing = gone;
    problem = undefined;
    try {
      await undoDelete(ws, vol, path, answer);
      undos = undos.filter((u) => u !== gone);
      say(m.filesBroughtBack({ path }));
    } catch (e) {
      const name = baseName(path);
      if (e instanceof NothingHeld) {
        undos = undos.filter((u) => u !== gone);
        problem = { text: m.filesNothingHeld({ name }) };
      } else {
        // Restored by someone else, or a volume that keeps no versions: there is nothing left to undo.
        if (isRefusal(e, "KRISHIV_FILE_NOT_DELETED", "KRISHIV_VOLUME_NOT_VERSIONED")) {
          undos = undos.filter((u) => u !== gone);
        }
        problem = { text: m.filesUndoFailed({ name, reason: refusal(e) }), at: path };
      }
    } finally {
      undoing = undefined;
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
      id="{id}-undo-{gone.answer.version}"
      class="k-btn k-btn--sm"
      type="button"
      aria-describedby="{id}-{gone.answer.version}"
      disabled={busy}
      onclick={() => undo(gone)}
    >
      {undoing === gone ? m.filesUndoing() : m.filesUndo()}
    </button>
  </div>
{/each}
{#if problem}
  {@const { text, at } = problem}
  <p role="alert">{text}</p>
  {#if at !== undefined}
    <div>
      <button class="k-btn k-btn--sm" type="button" onclick={() => (findDeleted = { at })}>
        {m.filesUndoVersions()}
      </button>
    </div>
  {/if}
{/if}

{#if moving}
  {@const name = baseName(moving.path)}
  <Confirm
    bind:open={moveOpen}
    title={m.filesMoveTitle({ name })}
    action={again ? m.filesRetry() : m.filesMove()}
    busy={busy || target === undefined || pathError !== undefined}
    onconfirm={confirmMove}
  >
    <div class="k-field">
      <label for="{id}-to">{m.filesMoveTo()}</label>
      <input
        id="{id}-to"
        class="k-input mono"
        bind:value={to}
        oninput={() => {
          pathRefused = false;
          again = false;
        }}
        aria-invalid={pathError !== undefined || pathRefused}
        aria-describedby={pathError !== undefined ? `${id}-path` : pathRefused ? `${id}-error` : undefined}
        autocomplete="off"
        spellcheck="false"
      />
      {#if pathError}<p id="{id}-path" role="alert">{pathError}</p>{/if}
    </div>
    {#if moving.file}<p>{sizeAndTime(moving.file)}</p>{/if}
    <p>{moving.file ? m.filesMoveBody() : m.filesMoveFolderBody()}</p>
    {#if busy && movedSoFar > 0}<p role="status">{m.filesMovedSoFar({ count: movedSoFar })}</p>{/if}
    {#if error}<p id="{id}-error" role="alert">{error}</p>{/if}
  </Confirm>
{/if}

{#if asking}
  {@const file = asking}
  <Confirm
    bind:open={askOpen}
    title={m.filesDeleteTitle({ name: baseName(file.path) })}
    action={m.filesDelete()}
    danger
    onconfirm={() => confirmRemove(file)}
  >
    <p>{sizeAndTime(file)}</p>
    <p>{m.filesDeleteForGood()}</p>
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
    at={findDeleted.at}
    {dateText}
    onrestored={(path) => {
      say(m.filesBroughtBack({ path }));
      void refresh();
    }}
    onclose={() => (findDeleted = undefined)}
  />
{/if}
