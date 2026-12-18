// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook's autosave: at most one save every 5 s while the person types,
// in the background, never blocking them; the header shows "Saving…", "Saved" or "Not saved: retrying". Every save
// sends the version it read as `If-Match`. A stale version stops the saving until the person reloads; a save refused
// because someone took editing over stops it for good (the page turns read-only).
import { holderOf, isChanged, type Holder } from "./calls.ts";

/** Save at most this often while typing. */
export const SAVE_EVERY_MS = 5_000;
/** After a failed save, try again this long after, doubling up to `RETRY_MAX_MS`. */
export const RETRY_FIRST_MS = 5_000;
export const RETRY_MAX_MS = 60_000;

export type NotebookSaveState =
  | { kind: "saved" }
  | { kind: "dirty" }
  | { kind: "saving" }
  | { kind: "retrying"; error: unknown }
  | { kind: "changed" }
  | { kind: "taken-over"; holder: Holder | undefined };

export type Timers = { set(fn: () => void, ms: number): unknown; clear(handle: unknown): void };

const realTimers: Timers = {
  set: (fn, ms) => setTimeout(fn, ms),
  clear: (h) => clearTimeout(h as ReturnType<typeof setTimeout>),
};

export class NotebookSaver {
  #write: (text: string, token: string) => Promise<string>;
  #onState: (s: NotebookSaveState) => void;
  #timers: Timers;
  #token: string;
  #saved: string;
  #text: string;
  #state: NotebookSaveState = { kind: "saved" };
  #timer: unknown;
  #writing: Promise<void> | undefined;
  #retryMs = RETRY_FIRST_MS;
  #epoch = 0;
  #disposed = false;

  constructor(options: {
    /** Writes `text` over the version `token`; answers the new token. */
    write: (text: string, token: string) => Promise<string>;
    onState: (s: NotebookSaveState) => void;
    /** The text and token of the version read. */
    text: string;
    token: string;
    timers?: Timers;
  }) {
    this.#write = options.write;
    this.#onState = options.onState;
    this.#timers = options.timers ?? realTimers;
    this.#text = options.text;
    this.#saved = options.text;
    this.#token = options.token;
  }

  get state(): NotebookSaveState {
    return this.#state;
  }

  /** The head's token as last read or saved: a restore's `if_version`. */
  get token(): string {
    return this.#token;
  }

  /** Whether the saving stopped (a stale version or a take over): edits are no longer written. */
  get stopped(): boolean {
    return this.#state.kind === "changed" || this.#state.kind === "taken-over";
  }

  /** The notebook's text changed. The first change after a save waits `SAVE_EVERY_MS`; later ones do not move it. */
  change(text: string): void {
    if (this.#disposed) return;
    this.#text = text;
    if (this.stopped || this.#writing) return;
    if (text === this.#saved) {
      this.#cancel();
      this.#set({ kind: "saved" });
      return;
    }
    if (this.#state.kind !== "retrying") this.#set({ kind: "dirty" });
    if (this.#timer === undefined) this.#arm(SAVE_EVERY_MS);
  }

  /** Writes now if anything is unsaved (leaving the page, a run, "Save now"). */
  async flush(): Promise<void> {
    this.#cancel();
    if (this.#disposed || this.stopped) return;
    while (this.#writing) await this.#writing;
    if (this.stopped || this.#text === this.#saved) return;
    const epoch = this.#epoch;
    const text = this.#text;
    this.#set({ kind: "saving" });
    const p = this.#once(text, epoch);
    this.#writing = p;
    try {
      await p;
    } finally {
      if (this.#writing === p) this.#writing = undefined;
    }
    if (epoch === this.#epoch && this.#state.kind === "saved" && this.#text !== this.#saved) {
      this.#set({ kind: "dirty" });
      this.#arm(SAVE_EVERY_MS);
    }
  }

  /** A newer version was loaded ("Reload"): its text and token are the saved state; a write in flight is forgotten. */
  reloaded(text: string, token: string): void {
    this.#epoch++;
    this.#cancel();
    this.#writing = undefined;
    this.#retryMs = RETRY_FIRST_MS;
    this.#text = text;
    this.#saved = text;
    this.#token = token;
    this.#set({ kind: "saved" });
  }

  dispose(): void {
    this.#disposed = true;
    this.#cancel();
  }

  async #once(text: string, epoch: number): Promise<void> {
    try {
      const token = await this.#write(text, this.#token);
      if (epoch !== this.#epoch) return;
      this.#token = token;
      this.#saved = text;
      this.#retryMs = RETRY_FIRST_MS;
      this.#set({ kind: "saved" });
    } catch (e) {
      if (epoch !== this.#epoch) return;
      const holder = holderOf(e);
      if (holder !== undefined || (e as { code?: string }).code === "KRISHIV_NOTEBOOK_BEING_EDITED") {
        this.#set({ kind: "taken-over", holder });
      } else if (isChanged(e)) {
        this.#set({ kind: "changed" });
      } else {
        this.#set({ kind: "retrying", error: e });
        this.#arm(this.#retryMs);
        this.#retryMs = Math.min(RETRY_MAX_MS, this.#retryMs * 2);
      }
    }
  }

  #arm(ms: number): void {
    this.#cancel();
    this.#timer = this.#timers.set(() => {
      this.#timer = undefined;
      void this.flush();
    }, ms);
  }

  #cancel(): void {
    if (this.#timer !== undefined) this.#timers.clear(this.#timer);
    this.#timer = undefined;
  }

  #set(s: NotebookSaveState): void {
    this.#state = s;
    if (!this.#disposed) this.#onState(s);
  }
}
