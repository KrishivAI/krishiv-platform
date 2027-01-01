// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console's addresses name a workspace (`/w/acme`); the server's routes take only its id so far and answer 404
// to a name. Until they take both, the client puts the id in a request's path here.

/** A workspace as the list answers it. */
export type Named = { readonly id: string; readonly name: string };

/** A workspace's id: `ws_` and a TypeID's 26 characters. A name of another form is looked up. */
const ID = /^ws_[0-7][0-9a-hjkmnp-tv-z]{25}$/;

/** Whether this is an id, and not a name still to be looked up. */
export const isWorkspaceId = (ws: string): boolean => ID.test(ws);

/** The workspace's segment of an API path, up to the next `/` or the `:` of a verb (`{ws}:restore`). */
const SEGMENT = /^(\/api\/v1\/(?:w|org\/workspaces)\/)([^/:?#]+)/;

/** A list this old is read again after a 404: the name may be another workspace's by now. */
const STALE_MS = 30_000;

/** The ids of the workspaces the person may see, by name: read once, and again when a name is missing. */
export class WorkspaceIds {
  #read: () => Promise<readonly Named[]>;
  #now: () => number;
  #names: Promise<ReadonlyMap<string, string>> | undefined;
  #readAt = 0;
  /** Each name's ids by all the lists that were read: a name can become another workspace's. */
  #all = new Map<string, Set<string>>();

  constructor(read: () => Promise<readonly Named[]>, now: () => number = Date.now) {
    this.#read = read;
    this.#now = now;
  }

  /**
   * The id of `ws`, a name or an id. A name the list does not have comes back as it is, and the server answers it
   * with its 404; a list that cannot be read throws its own error.
   */
  async idOf(ws: string): Promise<string> {
    if (isWorkspaceId(ws)) return ws;
    const held = this.#names;
    const id = (await this.#list()).get(ws);
    if (id !== undefined || held === undefined) return id ?? ws;
    // Not in the list held from before: it may be new. Requests that miss together share one read.
    if (this.#names === held) this.forget();
    return (await this.#list()).get(ws) ?? ws;
  }

  /** `path` with the workspace's id in place of its name; a path outside a workspace as it is. */
  async inPath(path: string): Promise<string> {
    const match = SEGMENT.exec(path);
    if (!match) return path;
    const [found = "", before = "", segment = ""] = match;
    return before + encodeURIComponent(await this.idOf(decodeURIComponent(segment))) + path.slice(found.length);
  }

  /** Whether a request by `ws`, a name or an id, can have gone to workspace `id`: by one of the lists read so far, as
   *  each request went by one of them. Asks nothing. */
  stoodFor(ws: string, id: string): boolean {
    return ws === id || !!this.#all.get(ws)?.has(id);
  }

  /** The next name is looked up anew: the session ended, or a workspace was made, renamed or deleted. */
  forget(): void {
    this.#names = undefined;
  }

  /** A request inside a workspace was answered 404. */
  notFound(): void {
    if (this.#now() - this.#readAt >= STALE_MS) this.forget();
  }

  #list(): Promise<ReadonlyMap<string, string>> {
    if (this.#names) return this.#names;
    this.#readAt = this.#now();
    const names = this.#read().then((items) => {
      for (const w of items) this.#all.set(w.name, (this.#all.get(w.name) ?? new Set()).add(w.id));
      return new Map(items.map((w) => [w.name, w.id]));
    });
    this.#names = names;
    // A failed read is not kept; its callers get the error.
    names.catch(() => {
      if (this.#names === names) this.forget();
    });
    return names;
  }
}
