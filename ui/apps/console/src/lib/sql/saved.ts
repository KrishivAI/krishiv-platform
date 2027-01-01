// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The editor's saved files (UI1-5b): a tab's text lives in the person's `me.files` volume, written 2 s after the
// last keystroke with the version token the file last showed. A token that is no longer the head answers `409
// KRISHIV_FILE_CHANGED`: the tab stops saving and says "Changed since you opened it"; nothing is written over
// another's change without the person's word. No browser framework here, so the controller is tested with plain
// timers.
import { samePerson, sameSession, signInAfter } from "#lib/person.ts";

/** The volume of My files. */
export const MY_FILES = "me.files";
/** Write this long after the last change. */
export const AUTOSAVE_IDLE_MS = 2_000;
/** The name a new tab's file gets, then "Untitled 2.sql" and on while a name is taken. */
export const UNTITLED = "Untitled";
/** A create stops looking for a free name after this many taken ones (then it says it could not save). */
export const UNTITLED_TRIES = 20;

/**
 * Where a tab stands with its file; `idle` is a tab with no file and nothing typed yet. `unserved`: the server does not
 * serve files: nothing is written, the tab keeps its text and it counts as unsaved.
 */
export type SaveState = "idle" | "saved" | "dirty" | "saving" | "failed" | "conflict" | "unserved";

/** A write's ticket was answered `404`: this server does not serve My files (0.1 has no files route). */
export class FilesNotServed extends Error {
  constructor() {
    super("files are not served");
    this.name = "FilesNotServed";
  }
}

/** What a write answers: the path the file now has and the token the next write sends. */
export type Written = { path: string; version_token: string };

/**
 * The client's check of a file path before any call (the catalog's own rules): no empty segment, no `.` or `..`,
 * no first segment `.versions` or `.staging`, at most 512 bytes. Null when the path is fine.
 */
export function pathProblem(path: string): "empty" | "segment" | "reserved" | "long" | null {
  if (path === "") return "empty";
  const parts = path.split("/");
  if (parts.some((p) => p === "" || p === "." || p === "..")) return "segment";
  if (parts[0] === ".versions" || parts[0] === ".staging") return "reserved";
  if (new TextEncoder().encode(path).length > 512) return "long";
  return null;
}

/** The `n`-th name a new tab's file tries: "Untitled.sql", "Untitled 2.sql", … */
export function untitledName(n: number): string {
  return n <= 1 ? `${UNTITLED}.sql` : `${UNTITLED} ${n}.sql`;
}

/** The copy a conflicted tab saves to: "late devices.sql" → "late devices (copy).sql", then "(copy 2)". */
export function copyName(path: string, n: number): string {
  const slash = path.lastIndexOf("/");
  const dir = path.slice(0, slash + 1);
  const file = path.slice(slash + 1);
  const dot = file.lastIndexOf(".");
  const [stem, ext] = dot > 0 ? [file.slice(0, dot), file.slice(dot)] : [file, ""];
  return `${dir}${stem} (${n <= 1 ? "copy" : `copy ${n}`})${ext}`;
}

/** The tab's label: the file's name without its folders, or "Untitled" before the first save. */
export function tabName(path: string | undefined): string {
  if (!path) return UNTITLED;
  return path.slice(path.lastIndexOf("/") + 1);
}

/** A file path as the editor route's `[...file]` part: each segment encoded, the slashes kept (`resolve` encodes nothing). */
export function encodePath(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}

/** The answer that means "someone wrote this file (or made one at this path) since you read it". */
export function isChanged(e: unknown): boolean {
  if (typeof e !== "object" || e === null) return false;
  const o = e as { status?: number; code?: string; errorClass?: string };
  return o.errorClass === "KRISHIV_FILE_CHANGED" || o.code === "KRISHIV_FILE_CHANGED" || o.status === 412;
}

/** The answer that a project manages the object: only its deploy changes it, so every later write is refused too. */
export function isManaged(e: unknown): boolean {
  return (e as { errorClass?: string } | null | undefined)?.errorClass === "KRISHIV_OBJECT_MANAGED_BY_PROJECT";
}

/** The server's answer that nothing was written. Without one (no connection, a 5xx) the write may have happened. */
function refused(e: unknown): boolean {
  const status = (e as { status?: number } | null)?.status;
  return status !== undefined && status >= 400 && status < 500 && status !== 408;
}

/** Throws once nothing more of a piece of work may be sent: `because`, or why. */
export type Check = (because?: unknown) => Promise<void>;

export type SaveIo = {
  /** Writes `text` at `path`; `token` undefined is a create that must not replace a file there. `mine` is asked before
   * each request of a create that takes more than one. */
  write(path: string, text: string, token: string | undefined, mine?: Check): Promise<Written>;
};

export type Timers = {
  set(fn: () => void, ms: number): unknown;
  clear(handle: unknown): void;
};

const realTimers: Timers = {
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

/**
 * Creates `text` at the first free `name(n)`, n from 1 to `UNTITLED_TRIES` ("Untitled.sql", "Untitled 2.sql", …): a
 * name already taken answers "changed" and the next is tried.
 */
export async function createFree(
  io: SaveIo,
  name: (n: number) => string,
  text: string,
  mine: Check = sameSession(),
): Promise<Written> {
  let last: unknown;
  await mine();
  for (let n = 1; n <= UNTITLED_TRIES; n++) {
    try {
      return await io.write(name(n), text, undefined, mine);
    } catch (e) {
      if (!isChanged(e)) throw e;
      await mine(e);
      last = e;
    }
  }
  throw last;
}

/**
 * One tab's autosave. `change()` on every edit; a write starts `AUTOSAVE_IDLE_MS` after the last one, one at a time,
 * and another follows if the text moved on meanwhile. A tab with no file creates "Untitled.sql" (or the first free
 * "Untitled n.sql") on its first save and reports the path through `onPath`. `onState` hears every change of state.
 */
export class Autosave {
  #io: SaveIo;
  #timers: Timers;
  #onState: (s: SaveState, error?: unknown) => void;
  #onPath: (path: string) => void;
  #path: string | undefined;
  #token: string | undefined;
  #saved: string;
  #text: string;
  #state: SaveState;
  #timer: unknown;
  #writing: Promise<void> | undefined;
  /** The last write got no clear answer: the server may hold its text, not `#saved`. */
  #unsure = false;
  #epoch = 0;
  /** Whose text this is: it is not written in the name of the next one. */
  #same = samePerson();
  #disposed = false;
  #dropped = false;

  constructor(options: {
    io: SaveIo;
    /** The text a tab with no file starts with: unchanged, it is never saved. */
    starter: string;
    onState: (s: SaveState, error?: unknown) => void;
    onPath?: (path: string) => void;
    timers?: Timers;
  }) {
    this.#io = options.io;
    this.#timers = options.timers ?? realTimers;
    this.#onState = options.onState;
    this.#onPath = options.onPath ?? (() => {});
    this.#saved = options.starter;
    this.#text = options.starter;
    this.#state = "idle";
  }

  get path(): string | undefined {
    return this.#path;
  }

  get state(): SaveState {
    return this.#state;
  }

  /** A file was read: its text and token are the saved state from now on (a write in flight is forgotten). */
  opened(path: string, text: string, token: string): void {
    this.#epoch++;
    this.#cancelTimer();
    this.#writing = undefined;
    this.#path = path;
    this.#token = token;
    this.#saved = text;
    this.#text = text;
    this.#unsure = false;
    this.#set("saved");
  }

  /** The tab's text changed. */
  change(text: string): void {
    if (this.#disposed) return;
    this.#text = text;
    if (this.#state === "conflict" || this.#state === "unserved") return;
    this.#cancelTimer();
    if (text === this.#saved && !this.#unsure) {
      if (!this.#writing) this.#set(this.#path ? "saved" : "idle");
      return;
    }
    if (!this.#writing) this.#set("dirty");
    this.#timer = this.#timers.set(() => void this.flush(), AUTOSAVE_IDLE_MS);
  }

  /** Writes now if anything is unsaved (leaving the page, a run, the person's retry). */
  async flush(): Promise<void> {
    this.#cancelTimer();
    if (this.#stopped()) return;
    while (this.#writing) await this.#writing;
    // The write waited for may have ended in a conflict, and the typing may have been dropped meanwhile.
    if (this.#stopped()) return;
    if (this.#text === this.#saved && !this.#unsure) return;
    const epoch = this.#epoch;
    const p = this.#write(this.#text, epoch);
    this.#writing = p;
    try {
      await p;
    } finally {
      if (this.#writing === p) this.#writing = undefined;
    }
    this.#rearm(epoch);
  }

  /** Nothing is written any more: the typing was dropped, or the person decides first. */
  #stopped(): boolean {
    return this.#disposed || this.#state === "conflict" || this.#state === "unserved";
  }

  /** After a write: typing that arrived meanwhile is saved `AUTOSAVE_IDLE_MS` from now (one timer only). */
  #rearm(epoch: number): void {
    if (epoch === this.#epoch && this.#state === "saved" && this.#text !== this.#saved) {
      this.#cancelTimer();
      this.#set("dirty");
      this.#timer = this.#timers.set(() => void this.flush(), AUTOSAVE_IDLE_MS);
    }
  }

  /** "Save as a copy" from a conflict: the tab's text goes to a new file next to the old one, and the tab follows. */
  async saveCopy(): Promise<void> {
    if (this.#state !== "conflict" || !this.#path) return;
    const base = this.#path;
    const epoch = ++this.#epoch;
    this.#cancelTimer();
    this.#set("saving");
    const text = this.#text;
    // The copy counts as the write in flight: typing meanwhile waits for it and then goes to the copy, never to
    // the file that conflicted.
    const p = (async () => {
      try {
        const w = await createFree(this.#io, (n) => copyName(base, n), text, this.#mine());
        if (epoch !== this.#epoch) return;
        this.#done(w, text);
      } catch (e) {
        if (epoch !== this.#epoch) return;
        this.#set("failed", e);
        signInAfter(e);
      }
    })();
    this.#writing = p;
    try {
      await p;
    } finally {
      if (this.#writing === p) this.#writing = undefined;
    }
    this.#rearm(epoch);
  }

  /**
   * Whether leaving now would lose typing, or leave another text stored than the one shown: a write on its way, or one
   * without a clear answer, may have stored a text that was undone since.
   */
  get unsaved(): boolean {
    return this.#writing !== undefined || this.#unsure || this.#text !== this.#saved;
  }

  /** Stops every timer and every later write (the tab is gone or its typing is dropped); a write in flight
   * finishes but changes nothing here. */
  dispose(): void {
    this.#disposed = true;
    this.#epoch++;
    this.#cancelTimer();
  }

  /** The person let the typing go: a write that was not sent yet is not sent either. */
  drop(): void {
    this.#dropped = true;
    this.dispose();
  }

  #kept(): void {
    if (this.#dropped) throw new Error("The text was dropped.");
  }

  /** For a create: the same session, and the typing was not dropped. */
  #mine(): Check {
    const mine = sameSession();
    return async (because) => {
      await mine(because);
      this.#kept();
    };
  }

  async #write(text: string, epoch: number): Promise<void> {
    this.#set("saving");
    const [path, token] = [this.#path, this.#token];
    let sent = false;
    try {
      let w: Written;
      if (path) {
        await this.#same();
        this.#kept();
        sent = true;
        w = await this.#io.write(path, text, token);
      } else {
        w = await createFree(this.#io, untitledName, text, this.#mine());
      }
      if (epoch !== this.#epoch) return;
      this.#done(w, text);
    } catch (e) {
      if (epoch !== this.#epoch) return;
      if (e instanceof FilesNotServed) {
        this.#set("unserved");
        return;
      }
      if (this.#path && (isChanged(e) || isManaged(e))) {
        this.#set("conflict", e);
        return;
      }
      if (this.#path && sent && !refused(e)) this.#unsure = true;
      // Refused or not sent, and undone since: what is stored is what shows.
      if (this.#path && !this.#unsure && this.#text === this.#saved) this.#set("saved");
      else this.#set("failed", e);
      signInAfter(e);
    }
  }

  #done(w: Written, text: string): void {
    const moved = w.path !== this.#path;
    this.#path = w.path;
    this.#token = w.version_token;
    this.#saved = text;
    this.#unsure = false;
    this.#set("saved");
    if (moved) this.#onPath(w.path);
  }

  #set(s: SaveState, error?: unknown): void {
    this.#state = s;
    this.#onState(s, error);
  }

  #cancelTimer(): void {
    if (this.#timer !== undefined) this.#timers.clear(this.#timer);
    this.#timer = undefined;
  }
}
