// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Workspace access: the member rows (membership joined with the roles bound here), who may be added, grants and their
// sources, and the chain of an explanation.
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/access.ts";
import { keys } from "#lib/query.ts";
import { endText } from "./ends.ts";

export type Member = components["schemas"]["Member"];
export type RoleBinding = components["schemas"]["RoleBinding"];
export type Grant = components["schemas"]["Grant"];
export type ObjectGrants = components["schemas"]["ObjectGrants"];
export type ChainLink = components["schemas"]["ChainLink"];

export const VERBS = ["USE", "READ", "WRITE", "RUN", "CREATE", "MANAGE"] as const;

/** The workspace roles a member may be given here, weakest first. */
export const ROLES = ["viewer", "operator", "admin"] as const;

/**
 * One row of Members: a membership, or a role held here without one (an organization admin). `role` is the strongest
 * role, "" for none; an organization admin's is read-only here (it is given in the organization, not here).
 */
export type Row = {
  id: string;
  name: string;
  kind: string;
  email?: string | undefined;
  role: string;
  /** Roles held besides `role`: a change of the role replaces them all. */
  also: string[];
  member: boolean;
  orgAdmin: boolean;
};

/** The strongest of the roles held: the last of `ROLES` that is there, else a word the console does not know yet. */
export function strongest(roles: readonly string[]): string {
  for (const r of [...ROLES].reverse()) if (roles.includes(r)) return r;
  return roles.find((r) => r !== "org_admin") ?? "";
}

/** The members, by name, then the principals that hold a role here without being members. */
export function rows(members: readonly Member[], bindings: readonly RoleBinding[]): Row[] {
  const bound = new Map(bindings.map((b) => [b.id, b]));
  const seen = new Set(members.map((mb) => mb.id));
  const row = (p: Member | RoleBinding, member: boolean): Row => {
    const roles: readonly string[] = bound.get(p.id)?.roles ?? [];
    return {
      id: p.id,
      name: p.name,
      kind: p.principal.kind,
      email: "email" in p ? p.email : undefined,
      role: strongest(roles),
      also: roles.filter((r) => r !== strongest(roles) && r !== "org_admin"),
      member,
      orgAdmin: roles.includes("org_admin"),
    };
  };
  const byName = (a: Row, b: Row) => a.name.localeCompare(b.name);
  return [
    ...members.map((mb) => row(mb, true)).sort(byName),
    ...bindings
      .filter((b) => !seen.has(b.id) && b.roles.length > 0)
      .map((b) => row(b, false))
      .sort(byName),
  ];
}

/** The lists of members: groups are the teams, people everyone else (service principals and agents too). */
export type Who = "people" | "groups";

/**
 * The rows of one list from the pages read so far. Who holds a role here without a membership comes last, and only
 * once every page is read (`complete`): before that a member of a later page would be shown as not being one. The
 * server searches the members; those rows come from the roles, so the same search (a prefix) is done on them here.
 */
export function listRows(
  who: Who,
  members: readonly Member[],
  bindings: readonly RoleBinding[],
  complete: boolean,
  search: string,
): Row[] {
  const q = search.trim().toLocaleLowerCase();
  const wanted = (r: Row) => (r.kind === "team") === (who === "groups");
  return rows(members, bindings).filter(
    (r) => wanted(r) && (r.member || (complete && r.name.toLocaleLowerCase().startsWith(q))),
  );
}

/** The most the principal picker answers; it has no further pages. */
export const PICKER_LIMIT = 20;

/** Those of `all` that are not members yet, in the server's order (exact names first). */
export function addable<T extends { id: string }>(all: readonly T[], members: readonly Member[]): T[] {
  const there = new Set(members.map((mb) => mb.id));
  return all.filter((p) => !there.has(p.id));
}

/** A principal's kind as the page says it; one the console does not know yet as the server wrote it. */
export function kindWord(kind: string): string {
  if (kind === "person") return m.kindPerson();
  if (kind === "team") return m.kindTeam();
  if (kind === "service_principal") return m.kindServicePrincipal();
  if (kind === "agent") return m.kindAgent();
  return kind;
}

/** A role as the page says it; "" is a member without one, an unknown word as the server wrote it. */
export function roleWord(role: string): string {
  if (role === "") return m.roleNone();
  if (role === "viewer") return m.roleViewer();
  if (role === "operator") return m.roleOperator();
  if (role === "admin") return m.roleAdmin();
  if (role === "org_admin") return m.roleOrgAdmin();
  return role;
}

/**
 * An object reference, `<kind>/<id>`, from what a person typed: a name without a kind is a catalog (`main`), a schema
 * (`main.ops`) or a table (`main.ops.readings`) by its parts. `undefined` when a part is missing.
 */
export function objectRef(text: string): string | undefined {
  const t = text.trim();
  if (/^[^/\s]+\/\S+$/.test(t)) return t;
  const parts = t.split(".");
  if (/[/\s]/.test(t) || parts.includes("")) return undefined;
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
  const parts = ref.slice(at + 1).split(".");
  if (at < 0 || parts.includes("")) return undefined;
  if (kind === "schema") return parts.length === 2 ? `catalog/${parts[0]}` : undefined;
  return parts.length === 3 ? `schema/${parts[0]}.${parts[1]}` : undefined;
}

/** A grant's verb: `CREATE` with the kind it creates. */
export function verbWord(verb: string, kind?: string): string {
  return verb === "CREATE" && kind ? m.verbCreate({ kind }) : verb;
}

/** Where a grant comes from; only a direct one can be removed here. */
export function sourceWord(source: Grant["source"]): string {
  if (source === "direct") return m.sourceDirect();
  if (typeof source === "object" && "inherited_from" in source)
    return m.sourceInherited({ object: objectWord(source.inherited_from) });
  if (typeof source === "object" && "role" in source) return m.sourceRole({ role: roleWord(source.role) });
  return m.sourceOther();
}

/** A principal's name where the answer carries one, else its id. */
export const nameOf = (p: { id: string; name?: string | undefined }): string => p.name ?? p.id;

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
function heldText({ verb, object: ref, held_by, through }: ChainLink): string {
  const object = objectWord(ref);
  if (held_by === "direct") return m.chainDirect({ verb, object });
  if (held_by === "team") return m.chainTeam({ verb, object, through: through ?? "" });
  if (held_by === "role") return m.chainRole({ verb, object, through: through ?? "" });
  if (held_by === "owner") return m.chainOwner({ verb, object });
  if (held_by === "missing") return m.chainMissing({ verb, object });
  return m.chainOther({ verb, object, how: held_by });
}

/** Every member of the workspace: the pickers need the whole list. */
export const membersQuery = (ws: string) => ({
  queryKey: keys.accessMembers(ws),
  queryFn: async () => {
    const items: Member[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/members", {
          params: { path: { ws }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** One list's members, a page at a time, found by the start of a name or an address. Under the members' key, so a
 * change of a membership reads it again. */
export const memberPagesQuery = (ws: string, who: Who, search: string) => ({
  queryKey: [...keys.accessMembers(ws), who, search.trim()] as const,
  queryFn: async ({ pageParam }: { pageParam: string | undefined }) =>
    body(
      await api.GET("/api/v1/w/{ws}/members", {
        params: {
          path: { ws },
          query: {
            page_size: 100,
            page_token: pageParam,
            ...(search.trim() ? { q: search.trim() } : {}),
            ...(who === "groups" ? { kind: "team" as const } : {}),
          },
        },
      }),
    ),
  initialPageParam: undefined as string | undefined,
  getNextPageParam: (last: { next_page_token?: string | null }) => last.next_page_token ?? undefined,
});

/** Every role bound in the workspace. */
export const rolesQuery = (ws: string) => ({
  queryKey: keys.accessRoles(ws),
  queryFn: async () => {
    const items: RoleBinding[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/w/{ws}/role-bindings", {
          params: { path: { ws }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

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
