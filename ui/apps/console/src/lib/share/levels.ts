// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The levels of the Share dialog over the grant verbs: which verbs a level holds on each kind of object, which level a
// set of verbs is, and what to grant and to remove to get from one to another.

/** The levels, weakest first. */
export const LEVELS = ["use", "view", "run", "edit", "manage"] as const;
export type Level = (typeof LEVELS)[number];

/** The verbs each kind takes, `MANAGE` (every kind takes it) and `CREATE` (no level holds it) left out. */
export const VERBS_OF: Readonly<Record<string, readonly string[]>> = {
  workspace: ["USE"],
  catalog: ["USE", "READ"],
  foreign_catalog: ["USE", "READ"],
  schema: ["USE", "READ"],
  connection: ["USE"],
  storage_credential: ["USE"],
  external_location: ["USE"],
  tag: ["USE", "READ", "WRITE"],
  table: ["READ", "WRITE"],
  streaming_table: ["READ", "WRITE"],
  view: ["READ"],
  metric_view: ["READ"],
  materialized_view: ["READ", "RUN"],
  volume: ["READ", "WRITE"],
  secret: ["READ"],
  function: ["RUN"],
  compute: ["RUN"],
  job: ["READ", "RUN", "WRITE"],
  pipeline: ["READ", "RUN", "WRITE"],
  dashboard: ["READ", "WRITE"],
  file: ["READ", "WRITE"],
  notebook: ["READ", "RUN", "WRITE"],
  saved_query: ["READ", "RUN", "WRITE"],
  alert: ["READ", "WRITE"],
  app: ["READ", "RUN"],
  deployment: ["READ"],
};

/** The kinds whose `READ` is that of all that lies in them, which takes their `USE` too: `READ` alone opens nothing. */
const CONTAINERS = ["catalog", "foreign_catalog", "schema"];

/** The kind in an object reference, `<kind>/<id>`. */
export const kindOf = (object: string): string => object.slice(0, object.indexOf("/"));

/** The verbs of `level` on `kind`; empty when the kind has no such level. */
export function verbsOf(kind: string, level: Level): readonly string[] {
  const takes = VERBS_OF[kind];
  if (!takes) return [];
  const has = (v: string) => takes.includes(v);
  switch (level) {
    case "manage":
      return [...takes, "MANAGE"];
    case "use":
      // Running is all there is to do with a compute or a function: the dialog calls it "use".
      if (has("USE")) return ["USE"];
      return has("RUN") && !has("READ") ? ["RUN"] : [];
    case "view":
      if (CONTAINERS.includes(kind)) return ["USE", "READ"];
      return has("READ") ? ["READ"] : [];
    case "run":
      return has("READ") && has("RUN") ? ["READ", "RUN"] : [];
    default:
      return has("WRITE") ? ["READ", "RUN", "WRITE"].filter(has) : [];
  }
}

const sameVerbs = (a: readonly string[], b: readonly string[]): boolean =>
  a.every((v) => b.includes(v)) && b.every((v) => a.includes(v));

/** The levels `kind` has, weakest first; none for a kind the console does not know. */
export const levelsOf = (kind: string): Level[] => LEVELS.filter((l) => verbsOf(kind, l).length > 0);

/** The levels an agent may be given: the server refuses it `WRITE`, `MANAGE`, `CREATE` and a secret's `READ`. */
export const agentLevels = (kind: string): Level[] =>
  kind === "secret" ? [] : levelsOf(kind).filter((l) => l !== "edit" && l !== "manage");

/**
 * The level that is exactly the verbs held; `MANAGE` covers the others. `undefined` when they make no level, so that no
 * level hides a verb. A verb the kind does not take does nothing on it (the `USE` a table has from its catalog).
 */
export function levelOf(kind: string, verbs: readonly string[]): Level | undefined {
  const levels = levelsOf(kind);
  if (verbs.includes("MANAGE")) return levels.includes("manage") ? "manage" : undefined;
  const held = verbs.filter((v) => VERBS_OF[kind]?.includes(v));
  return levels.find((l) => sameVerbs(verbsOf(kind, l), held));
}

/**
 * The levels a person may ask for. Managing is given by sharing, never asked for; a kind without reading (a compute)
 * takes no request, a catalog or schema takes none (the request is for the one thing in it), and a secret never does.
 */
export function requestLevels(object: string): Level[] {
  const kind = kindOf(object);
  const levels = levelsOf(kind);
  if (kind === "secret" || CONTAINERS.includes(kind) || !levels.includes("view")) return [];
  return levels.filter((l) => l !== "manage");
}

/** The level whose verbs are exactly those asked for. `undefined` when none is, so that no other level stands for them. */
export const askedLevel = (object: string, verbs: readonly string[]): Level | undefined =>
  levelsOf(kindOf(object)).find((l) => sameVerbs(verbsOf(kindOf(object), l), verbs));

/**
 * What to grant and what to remove so that somebody who holds `held` holds `level`. The grant goes first, so a call
 * that fails leaves the old access or more, never less than both. `CREATE` belongs to no level and is left alone.
 */
export function difference(kind: string, held: readonly string[], level: Level): { grant: string[]; remove: string[] } {
  const wanted = verbsOf(kind, level);
  return {
    grant: wanted.filter((v) => !held.includes(v)),
    remove: held.filter((v) => v !== "CREATE" && !wanted.includes(v)),
  };
}
