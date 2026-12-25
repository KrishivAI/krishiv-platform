// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// People of the organization: the list's filters, and the Add people box read as one person per
// line.
import type { components } from "#lib/api/schema.gen.ts";
import { api, ApiError, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/people.ts";
import { stateWord, type Person } from "#lib/people/state.ts";
import { keys } from "#lib/query.ts";

export { peopleQuery, stateTone, stateWord, type Person } from "#lib/people/state.ts";
export type NewPerson = components["schemas"]["NewPerson"];
export type AddedPerson = components["schemas"]["AddedPerson"];
export type OneUseCode = components["schemas"]["OneUseCode"];
export type OwnedObject = components["schemas"]["OwnedObject"];

/** The filter chips, in the wireframe's order; `any` shows everyone. */
export const STATE_FILTERS = ["any", "pending", "active", "deactivated"] as const;
export type StateFilter = (typeof STATE_FILTERS)[number];

/** The most lines one Add takes: each is its own request and its own invitation link. */
export const MAX_LINES = 100;

export function filterWord(f: StateFilter): string {
  return f === "any" ? m.filterAny() : stateWord(f);
}

/** The people in the chosen state whose name or email holds the search text (any case, spaces at the ends
 * ignored). */
export function filterPeople(people: readonly Person[], state: StateFilter, search: string): Person[] {
  const q = search.trim().toLocaleLowerCase();
  return people.filter(
    (p) =>
      (state === "any" || p.state === state) &&
      (q === "" || p.name.toLocaleLowerCase().includes(q) || p.email.toLocaleLowerCase().includes(q)),
  );
}

/** How many people each chip would show. */
export function stateCounts(people: readonly Person[]): Record<StateFilter, number> {
  const out: Record<StateFilter, number> = { any: people.length, pending: 0, active: 0, deactivated: 0 };
  for (const p of people)
    if (p.state === "pending" || p.state === "active" || p.state === "deactivated") out[p.state]++;
  return out;
}

/** The teams column: the names, by name; empty when the person is in none. */
export function teamsText(p: Person): string {
  return p.teams
    .map((t) => t.name)
    .sort((a, b) => a.localeCompare(b))
    .join(", ");
}

/** A role held in a workspace, in the words of the role picker; a role the console does not know yet as the server
 * wrote it. */
export function roleWord(role: string): string {
  return (ADD_ROLES as readonly string[]).includes(role) ? addRoleWord(role as AddRole) : role;
}

/** The workspaces column, one `workspace: role` per direct membership, by
 * workspace name. */
export function workspaceRoles(p: Person): string[] {
  return [...p.workspaces]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((w) => m.workspaceRole({ workspace: w.name, role: roleWord(w.role) }));
}

/**
 * The last sign-in as the row says it: Never before the first, Today or Yesterday by the viewer's calendar,
 * otherwise the date.
 */
export function lastSignIn(p: Person, now: Date, date: Intl.DateTimeFormat): string {
  if (p.last_sign_in_at === undefined) return m.signInNever();
  const at = new Date(p.last_sign_in_at);
  // The calendar day in the formatter's time zone (the viewer's setting), not the browser's.
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone: date.resolvedOptions().timeZone,
    year: "numeric",
    month: "numeric",
    day: "numeric",
  });
  const day = (d: Date) => {
    const n = (t: string) => Number(parts.formatToParts(d).find((x) => x.type === t)?.value);
    return Date.UTC(n("year"), n("month") - 1, n("day"));
  };
  const days = Math.round((day(now) - day(at)) / 86_400_000);
  if (days === 0) return m.signInToday();
  if (days === 1) return m.signInYesterday();
  return date.format(at);
}

/** Suspend's new owner, for its refusals: their name, and a workspace's name by id (the id when unknown). */
export type Reassign = { target?: string; wsName?: (id: string) => string | undefined };

/**
 * The workspaces a `409 reassign_not_member` names. The key is not pinned in the API yet, so `workspaces` may
 * hold ids or `{id, name}` objects; anything else names none.
 */
export function notMemberOf(error: ApiError, wsName: (id: string) => string | undefined = () => undefined): string[] {
  const details = error.body?.details;
  if (details === undefined || Array.isArray(details)) return [];
  const list: unknown = (details as Record<string, unknown>)["workspaces"];
  if (!Array.isArray(list)) return [];
  return list.flatMap((w: unknown) => {
    if (typeof w === "string") return [wsName(w) ?? w];
    if (typeof w === "object" && w !== null) {
      const { id, name } = w as { id?: unknown; name?: unknown };
      if (typeof name === "string") return [name];
      if (typeof id === "string") return [wsName(id) ?? id];
    }
    return [];
  });
}

/**
 * What the page says when the server refuses a change to a person for a reason of its own: the invitation was
 * already accepted, an admin suspending themselves, the last admin, a new owner Suspend cannot hand things to;
 * `undefined` for any other error, which the page shows as the server wrote it. A reset of the caller's own
 * sign-in, or under `oidc_only`, is refused too.
 */
export function refusal(error: unknown, name: string, reassign: Reassign = {}): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  const target = reassign.target ?? m.theNewOwner();
  if (error.code === "reassign_not_member") {
    const where = notMemberOf(error, reassign.wsName);
    if (where.length === 0) return m.reassignNotMemberAny({ target, name });
    return m.reassignNotMember({ target, name, workspaces: where.join(", ") });
  }
  if (error.code === "reassign_inactive") return m.reassignInactive({ target, name });
  if (error.code === "reassign_kind") return m.reassignKind({ name });
  if (error.code === "reassign_unknown") return m.reassignUnknown();
  if (error.code === "reassign_self") return m.reassignSelf({ name });
  if (error.code === "person_not_pending") return m.notPending({ name });
  if (error.code === "deactivate_self") return m.deactivateSelf();
  if (error.code === "last_admin") return m.lastAdmin({ name });
  if (error.code === "reset_self") return m.resetSelf();
  if (error.code === "reset_oidc_only") return m.resetOidcOnly({ name });
  return undefined;
}

export type LineError = { line: number; text: string; reason: string };
export type ParsedLines = { people: NewPerson[]; errors: LineError[] };

// One address: something, an @, a domain with a dot. The server checks it again; this only catches a
// typo before a request.
const EMAIL = /^[^\s@<>,;]+@[^\s@<>,;]+\.[^\s@<>,;]+$/;

/**
 * The Add people box, one person per line: `Name <email>`, `Name, email` or `email, Name` (a CSV row; a header
 * row `name,email` is skipped), or a bare `email`, whose name is then the part before the @. Blank lines are
 * skipped; an address given twice is added once; a line without one valid address is an error that names it.
 */
export function parseLines(text: string): ParsedLines {
  const people: NewPerson[] = [];
  const errors: LineError[] = [];
  const seen = new Set<string>();
  const lines = text.split(/\r?\n/);
  lines.forEach((raw, i) => {
    const line = raw.trim();
    if (line === "") return;
    if (/^"?name"?\s*[,;\t]\s*"?e-?mail"?$|^"?e-?mail"?\s*[,;\t]\s*"?name"?$/i.test(line)) return;
    const person = parseLine(line);
    if (typeof person === "string") {
      errors.push({ line: i + 1, text: line, reason: person });
      return;
    }
    const key = person.email.toLocaleLowerCase();
    if (seen.has(key)) return;
    seen.add(key);
    people.push(person);
  });
  return { people, errors };
}

/** One line as a person, or the reason it is not one. */
function parseLine(line: string): NewPerson | string {
  const unquote = (s: string) =>
    s
      .trim()
      .replace(/^"(.*)"$/, "$1")
      .trim();
  const angled = /^(.*)<([^<>]+)>$/.exec(line);
  let name: string;
  let email: string;
  if (angled && /[<>]/.test(angled[1] ?? "")) return m.lineManyEmails();
  if (angled) {
    name = unquote(angled[1] ?? "");
    email = (angled[2] ?? "").trim();
  } else {
    const fields = splitFields(line).filter((f) => f !== "");
    // An address field is one word with an @ after its first character (so "@alice@example.com" is a bad address,
    // not a handle); a name may hold an @ between words ("Support @ Acme") or be a handle ("@alice").
    const isAddress = (f: string) => f.lastIndexOf("@") > 0 && !/\s/.test(f);
    const at = fields.filter(isAddress);
    if (at.length !== 1) return at.length === 0 ? m.lineNoEmail() : m.lineManyEmails();
    email = at[0] ?? "";
    name = fields.filter((f) => !isAddress(f)).join(" ");
  }
  if (!EMAIL.test(email)) return m.lineBadEmail({ email });
  if (name === "") name = email.slice(0, email.indexOf("@"));
  return { name, email };
}

/** A CSV row's fields, split at `,`, `;` or a tab outside double quotes, each trimmed and unquoted (`""` is one
 * quote inside a quoted field). */
export function splitFields(line: string): string[] {
  const fields: string[] = [];
  let field = "";
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quoted) {
      if (c === '"' && line[i + 1] === '"') {
        field += '"';
        i++;
      } else if (c === '"') quoted = false;
      else field += c;
    } else if (c === '"' && field.trim() === "") {
      field = "";
      quoted = true;
    } else if (c === "," || c === ";" || c === "\t") {
      fields.push(field.trim());
      field = "";
    } else field += c;
  }
  fields.push(field.trim());
  return fields;
}

/** One person, with the `version` a rename is based on. */
export const personQuery = (id: string) => ({
  queryKey: keys.person(id),
  queryFn: async () => body(await api.GET("/api/v1/org/people/{person}", { params: { path: { person: id } } })),
});

/** Everything the person owns (the server's order: workspace, kind, id), every page: Suspend offers to move it all. */
export const ownedQuery = (id: string) => ({
  queryKey: keys.personOwned(id),
  queryFn: async () => {
    const items: OwnedObject[] = [];
    let page_token: string | undefined;
    do {
      const page = body(
        await api.GET("/api/v1/org/people/{person}/owned", {
          params: { path: { person: id }, query: { page_size: 1000, page_token } },
        }),
      );
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** The kind of an owned object as the page says it; a kind the console does not know yet as the server wrote it. */
export function kindWord(kind: string): string {
  if (kind === "job") return m.kindJob();
  if (kind === "compute") return m.kindCompute();
  return kind;
}

/**
 * Who may take over what a suspended person owns: the other active people, by name. Unmanaged service principals
 * come with their own page.
 */
export function newOwners(people: readonly Person[], leaving: string): Person[] {
  return people.filter((p) => p.state === "active" && p.id !== leaving).sort((a, b) => a.name.localeCompare(b.name));
}

/** A rename's name: trimmed; the reason it cannot be sent, or `undefined`. */
export function nameProblem(name: string): string | undefined {
  if (name.trim() === "") return m.nameRequired();
  return undefined;
}

/** The roles Add people offers in the chosen workspace; `member` binds no role. */
export const ADD_ROLES = ["member", "viewer", "operator", "admin"] as const;
export type AddRole = (typeof ADD_ROLES)[number];
/** Viewer: a new person reads before they change anything. */
export const ADD_ROLE_DEFAULT: AddRole = "viewer";

export function addRoleWord(role: AddRole): string {
  if (role === "viewer") return m.roleViewer();
  if (role === "operator") return m.roleOperator();
  if (role === "admin") return m.roleAdmin();
  return m.roleMember();
}

/** What Add people sets on each person after their `201`. */
export type Joining = {
  teams: readonly { id: string; name: string }[];
  workspace?: { id: string; name: string };
  role: AddRole;
};

/** A workspace as a person's or a team's row names it, with the role held there. */
type HeldRole = { id: string; name: string; role: string };

/** The workspaces Add people offers: those where the caller is admin, in their own right or through one of their
 * teams, by name. `/w/{ws}/members` and `/w/{ws}/role-bindings` ask for that workspace's admin (X1); being an
 * organization admin is not enough, so any other workspace would only fail for every person. Phase 1's workspace
 * roles are the fixed viewer, operator and admin (X7), so only `admin` passes X1. */
export function adminWorkspaces(
  me: { workspaces: readonly HeldRole[]; teams: readonly { id: string }[] },
  teams: readonly { id: string; workspaces: readonly HeldRole[] }[],
): { id: string; name: string }[] {
  const mine = new Set(me.teams.map((t) => t.id));
  const held = [...me.workspaces, ...teams.filter((t) => mine.has(t.id)).flatMap((t) => t.workspaces)];
  const byId = new Map<string, { id: string; name: string }>();
  for (const w of held) if (w.role === "admin") byId.set(w.id, { id: w.id, name: w.name });
  return [...byId.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/** One membership call after an add, in the order they are sent: teams, then the workspace, then its role. */
export type JoinStep =
  | { kind: "team"; team: string; name: string }
  | { kind: "workspace"; ws: string; name: string }
  | { kind: "role"; ws: string; name: string; role: Exclude<AddRole, "member"> };

export function joinSteps(j: Joining): JoinStep[] {
  const steps: JoinStep[] = j.teams.map((t) => ({ kind: "team", team: t.id, name: t.name }));
  if (j.workspace) {
    steps.push({ kind: "workspace", ws: j.workspace.id, name: j.workspace.name });
    if (j.role !== "member") steps.push({ kind: "role", ws: j.workspace.id, name: j.workspace.name, role: j.role });
  }
  return steps;
}

/** A failed step as the callout names it. */
export function joinStepWord(s: JoinStep): string {
  if (s.kind === "team") return m.joinTeam({ team: s.name });
  if (s.kind === "workspace") return m.joinWorkspace({ workspace: s.name });
  return m.joinRole({ role: addRoleWord(s.role), workspace: s.name });
}
