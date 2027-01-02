// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Object references as people type and read them, grants and their sources, and the chain of an explanation.
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/access.ts";
import { keys } from "#lib/query.ts";
import { endText } from "./ends.ts";
import { roleWord, type ChainLink, type Grant, type ObjectGrants } from "./model.ts";
import { nameOf } from "./name.ts";

/** One part of a dotted name: in backquotes, where a doubled one stands for itself, or without `.` and backquotes. */
const PART = /`(?:[^`]|``)+`|[^.`]+/y;

/** The parts of a dotted name as they are written, backquotes included; `undefined` when it is not one. */
function partsOf(name: string): string[] | undefined {
  const parts: string[] = [];
  for (let at = 0; ; at++) {
    PART.lastIndex = at;
    const part = PART.exec(name)?.[0];
    if (part === undefined) return undefined;
    parts.push(part);
    at += part.length;
    if (at === name.length) return parts;
    if (name[at] !== ".") return undefined;
  }
}

/**
 * An object reference, `<kind>/<id or name>`, from what a person typed: a name without a kind is a catalog (`main`), a
 * schema (`main.ops`) or a table (`main.ops.readings`) by its parts, and a part with a space, a `.` or a `/` in it is
 * then in backquotes. `undefined` when a part is missing.
 */
export function objectRef(text: string): string | undefined {
  const t = text.trim();
  if (/^[^/\s`]+\/\S/.test(t)) return t;
  const parts = partsOf(t);
  if (!parts || parts.some((part) => !part.startsWith("`") && /[/\s]/.test(part))) return undefined;
  return `${["catalog", "schema"][parts.length - 1] ?? "table"}/${t}`;
}

/** An object reference as the page says it: `table/main.ops.readings` is "table main.ops.readings". */
export function objectWord(ref: string): string {
  const at = ref.indexOf("/");
  return at < 0 ? ref : `${ref.slice(0, at).replaceAll("_", " ")} ${ref.slice(at + 1)}`;
}

/** What an object is in, by its dotted name: its schema, or a schema's catalog. `undefined` when the name does not say. */
export function parentRef(ref: string): string | undefined {
  const at = ref.indexOf("/");
  const kind = ref.slice(0, at);
  const parts = partsOf(ref.slice(at + 1));
  if (at < 0 || !parts) return undefined;
  if (kind === "schema") return parts.length === 2 ? `catalog/${parts[0]}` : undefined;
  return parts.length === 3 ? `schema/${parts[0]}.${parts[1]}` : undefined;
}

/** A verb as the page says it, `READ` is "read"; `CREATE` with the kind it creates. */
export function verbWord(verb: string, kind?: string): string {
  return verb === "CREATE" && kind ? m.verbCreate({ kind }) : verb.toLowerCase();
}

/** Where a grant comes from; only a direct one can be removed here. */
export function sourceWord(source: Grant["source"]): string {
  if (source === "direct") return m.sourceDirect();
  if (typeof source === "object" && "inherited_from" in source)
    return m.sourceInherited({ object: objectWord(source.inherited_from) });
  if (typeof source === "object" && "role" in source) return m.sourceRole({ role: roleWord(source.role) });
  return m.sourceOther();
}

/** What a warning about a grant on `object` says. */
export function warningText(w: ObjectGrants["warnings"][number], object: string): string {
  const name = nameOf(w.grantee);
  if (w.code === "parent_not_visible") {
    const up = parentRef(object);
    if (!up) return m.warnParentAny({ name });
    const parent = objectWord(up);
    return up.startsWith("schema/") ? m.warnParentSchema({ name, parent }) : m.warnParent({ name, parent });
  }
  if (w.code === "already_inherited") return m.warnInherited({ name });
  return m.warnOther({ name });
}

/** One link of an explanation's chain, with its end when it has one. */
export function chainText(link: ChainLink): string {
  const text = heldText(link);
  return link.expires_at ? m.chainEnds({ link: text, when: endText(link.expires_at) }) : text;
}

/** How a link is held; `held_by` is an open value. */
function heldText({ verb: held, object: ref, held_by, through }: ChainLink): string {
  const verb = verbWord(held);
  const object = objectWord(ref);
  if (held_by === "direct") return m.chainDirect({ verb, object });
  if (held_by === "team") return m.chainTeam({ verb, object, through: through ?? "" });
  if (held_by === "role") return m.chainRole({ verb, object, through: through ?? "" });
  if (held_by === "owner") return m.chainOwner({ verb, object });
  if (held_by === "missing") return m.chainMissing({ verb, object });
  return m.chainOther({ verb, object, how: held_by });
}

/** The grants on one object, of everyone or of one principal (and the teams it is in). */
export const grantsQuery = (ws: string, object: string, grantee: string) => ({
  queryKey: keys.grants(ws, object, grantee),
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/grants", {
        params: { path: { ws }, query: { object, ...(grantee ? { grantee } : {}) } },
      }),
    ),
  enabled: object !== "",
});
