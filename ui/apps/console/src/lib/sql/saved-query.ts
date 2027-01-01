// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The SQL page's saved queries. One opens beside the files of My files, under an address of its own
// (`…/sql/query:<name>`), and saves itself through the same `Autosave`: its path is that key and its token is the
// object's version, so a save after somebody else's is refused (412) and nothing is written over.
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components, paths } from "#lib/api/schema.gen.ts";
import { sameSession } from "#lib/person.ts";
import type { Check, SaveIo, Written } from "./saved.ts";

type SavedQueryObject = components["schemas"]["SavedQueryObject"];
type Sent = paths["/api/v1/w/{ws}/saved-queries"]["post"]["requestBody"]["content"]["application/json"]["document"];

const PREFIX = "query:";
const NAME = /^[a-z][a-z0-9_]{0,63}$/;
/** The version of the document this console writes. */
const DOCUMENT_VERSION = 1;
/** A create stops looking for a free name after this many taken ones. */
const NAME_TRIES = 20;

/** The page's key of a saved query, which is also the last part of its address. */
export const savedQueryPath = (name: string): string => PREFIX + name;

/** The saved query a key names; undefined for a file of My files. */
export function savedQueryName(path: string): string | undefined {
  const name = path.startsWith(PREFIX) ? path.slice(PREFIX.length) : "";
  return NAME.test(name) ? name : undefined;
}

/**
 * The name a title gets, which other documents call the query by: "Volume by symbol" is `volume_by_symbol`. The
 * `n`-th try ends in the number. A title with no letter of the alphabet is `query`.
 */
export function nameOfTitle(title: string, n = 1): string {
  const words = title
    .normalize("NFKD")
    .replace(/\p{M}/gu, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "_")
    .replace(/^[^a-z]+/, "");
  const end = n > 1 ? `_${n}` : "";
  return ((words || "query").slice(0, 64 - end.length).replace(/_+$/, "") || "query") + end;
}

/**
 * The key of one Save's create whose answer did not come. The next try begins with that name, not with the first one:
 * a name that was taken may be free by then, and the query that was perhaps made would be made once more under it. Sent
 * again with the key it had, the server gives the query it made instead of making another.
 */
export type CreateKeys = Map<string, string>;

/** The other fields of a document. */
export type Like = Record<string, unknown>;

/**
 * Saves `sql` as a new query; a name already taken gets a number. `keys` lives as long as the Save may be tried
 * again; `like` is the document whose other fields (parameters, compute, description) the new one takes over. Nothing
 * more is sent once `mine` throws.
 */
export async function createSavedQuery(
  ws: string,
  title: string,
  sql: string,
  keys: CreateKeys,
  like?: Like,
  mine: Check = sameSession(),
): Promise<SavedQueryObject> {
  const document = { version: DOCUMENT_VERSION, ...like, title: title.trim(), sql } as unknown as Sent;
  let taken: unknown;
  const numbered = (n: number) => {
    const write = { name: nameOfTitle(title, n), document };
    return { write, of: JSON.stringify([ws, write]) };
  };
  await mine();
  let first = 1;
  for (let n = 1; n <= NAME_TRIES; n++) if (keys.has(numbered(n).of)) first = n;
  for (let n = first; n <= NAME_TRIES; n++) {
    const { write, of } = numbered(n);
    const key = keys.get(of) ?? crypto.randomUUID();
    keys.set(of, key);
    try {
      const made = body(
        await api.POST("/api/v1/w/{ws}/saved-queries", {
          params: { path: { ws } },
          headers: { "Idempotency-Key": key },
          body: write,
        }),
      );
      keys.clear();
      return made;
    } catch (e) {
      if (!(e instanceof ApiError) || e.errorClass !== "KRISHIV_OBJECT_NAME_TAKEN") throw e;
      await mine(e);
      keys.delete(of);
      taken = e;
    }
  }
  throw taken;
}

/** The title a query is listed by; its name when the title is empty. */
export function titleOf(q: SavedQueryObject): string {
  const { title } = q.document as { title?: unknown };
  return typeof title === "string" && title.trim() !== "" ? title : q.name;
}

/**
 * Writes the open query `q`. The document goes back as it was read, fields this console does not know included, with
 * only its text changed. A write without a token is the copy a conflict asks for: a new query beside this one, the
 * same but for its text and title. `onWritten` hears what is stored now, and whether it is such a new query.
 */
export function savedQueryIo(
  ws: string,
  q: SavedQueryObject,
  onWritten: (q: SavedQueryObject, isNew: boolean) => void = () => {},
): SaveIo {
  let held = q;
  const keys: CreateKeys = new Map();
  return {
    async write(_path: string, sql: string, token: string | undefined, mine?: Check): Promise<Written> {
      held =
        token === undefined
          ? await createSavedQuery(ws, `${titleOf(held)} (copy)`, sql, keys, held.document, mine)
          : body(
              await api.PATCH("/api/v1/w/{ws}/saved-queries/{saved_query}", {
                params: { path: { ws, saved_query: held.id }, header: ifMatch(Number(token)) },
                body: { document: { ...held.document, sql } as unknown as Sent },
              }),
            );
      onWritten(held, token === undefined);
      return { path: savedQueryPath(held.name), version_token: String(held.version) };
    },
  };
}
