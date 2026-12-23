// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Who has access to an object, one row a person (or team, or agent) instead of one a verb, and the same for the lists
// of what was shared: the rows of the grants answer and of `/shared`, grouped.
import { ended } from "#lib/access/ends.ts";
import type { Grant } from "#lib/access/model.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { kindOf, levelOf, type Level } from "./levels.ts";

export type Shared = components["schemas"]["Shared"];
type Ref = components["schemas"]["PrincipalRef"];

export type Person = {
  who: Ref;
  level?: Level | undefined;
  /** The verbs held, for a set that makes no level; `CREATE` is in `creates`. */
  verbs: string[];
  /** The kinds the person may create here. */
  creates: string[];
  /** The first end among the rows: what the level is good for. A `MANAGE` has none and covers the rest. */
  until?: string | undefined;
};
/** Access from a parent or a role: shown, changed where it was given. */
export type Inherited = Person & { from: Exclude<Grant["source"], "direct"> };

/** The first of the ends given; ISO instants of the server all have one zone, so the text's order is time's. */
export const first = (ends: readonly (string | undefined)[]): string | undefined =>
  ends.filter((e) => e !== undefined).sort((a, b) => Date.parse(a) - Date.parse(b))[0];

function person(kind: string, rows: readonly Pick<Grant, "verb" | "kind" | "grantee" | "expires_at">[]): Person {
  const verbs = [...new Set(rows.filter((r) => r.verb !== "CREATE").map((r) => r.verb))];
  const lasting = rows.filter((r) => verbs.length === 0 || r.verb !== "CREATE");
  const until = verbs.includes("MANAGE") ? undefined : first(lasting.map((r) => r.expires_at));
  return {
    who: (rows[0] as Pick<Grant, "grantee">).grantee,
    level: levelOf(kind, verbs),
    verbs,
    creates: rows.filter((r) => r.verb === "CREATE").map((r) => r.kind),
    ...(until && { until }),
  };
}

function grouped<T>(items: readonly T[], key: (item: T) => string): T[][] {
  const groups = new Map<string, T[]>();
  for (const item of items) {
    const at = groups.get(key(item));
    if (at) at.push(item);
    else groups.set(key(item), [item]);
  }
  return [...groups.values()];
}

/** The people `object` was shared with directly, the owner left out; a grant that ended gives nothing. */
export function direct(object: string, items: readonly Grant[], owner: string | undefined, now: number): Person[] {
  const rows = items.filter((g) => g.source === "direct" && g.grantee.id !== owner && !ended(g.expires_at, now));
  return grouped(rows, (g) => g.grantee.id).map((rows) => person(kindOf(object), rows));
}

/** The access that comes from a parent or a role, a row for each person and source. */
export function inherited(object: string, items: readonly Grant[], now: number): Inherited[] {
  const rows = items.filter((g) => g.source !== "direct" && !ended(g.expires_at, now));
  return grouped(rows, (g) => `${g.grantee.id} ${JSON.stringify(g.source)}`).map((rows) => ({
    ...person(kindOf(object), rows),
    from: (rows[0] as Grant).source as Inherited["from"],
  }));
}

/** What a list of shares shows as one row: an object, for one grantee, from one person. */
export type Share = Person & { id: string; object: string; name: string; by: Ref; at: string };

/** The rows of `/shared` as shares, each at its first row's place; `at` is when the newest of its rows was given. */
export function shares(items: readonly Shared[], now: number): Share[] {
  const rows = items.filter((s) => !ended(s.expires_at, now));
  return grouped(rows, (s) => `${s.object} ${s.grantee.id} ${s.granted_by.id}`).map((rows) => {
    const newest = rows.at(-1) as Shared;
    return {
      ...person(kindOf(newest.object), rows),
      id: (rows[0] as Shared).id,
      object: newest.object,
      name: newest.name,
      by: newest.granted_by,
      at: newest.granted_at,
    };
  });
}
