// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Inviting people: the addresses typed, and what is set on each person after their invitation. Apart from `model.ts`,
// so that a person's page does not load it.
import * as m from "#lib/i18n/gen/addpeople.ts";
import type { NewPerson } from "#lib/people/model.ts";
import { addRoleWord, type AddRole } from "#lib/people/state.ts";

/** The most lines one Add takes: each is its own request and its own invitation link. */
export const MAX_LINES = 100;

export type LineError = { line: number; text: string; reason: string };
export type ParsedLines = { people: NewPerson[]; errors: LineError[] };

// One address: something, an @, a domain with a dot. The server checks it again; this only catches a
// typo before a request.
const EMAIL = /^[^\s@<>,;]+@[^\s@<>,;]+\.[^\s@<>,;]+$/;

/**
 * The Invite box, several addresses with commas between them or one person per line: `Name <email>`, `Name, email` or
 * `email, Name` (a CSV row; a header row `name,email` is skipped), or a bare `email`, whose name is then the part before the @. Blank lines are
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
    for (const part of peopleOf(line)) {
      const person = parseLine(part);
      if (typeof person === "string") {
        errors.push({ line: i + 1, text: part, reason: person });
        continue;
      }
      const key = person.email.toLocaleLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      people.push(person);
    }
  });
  return { people, errors };
}

/** A person as `parseLines` reads them back, also beside others on one line: a name with a separator is quoted. */
export function lineOf({ name, email }: NewPerson): string {
  return `${/[,;\t"<>]/.test(name) ? `"${name.replaceAll('"', '""')}"` : name} <${email}>`;
}

/** Several people on one line: each part between commas has an address of its own. Any other line is one person's. The
 * parts keep their quotes: what a name holds is no separator to `parseLine` either. */
function peopleOf(line: string): string[] {
  const parts = splitFields(line, true).filter((f) => f !== "" && f !== '""');
  const own = parts.filter(
    (f) => /<[^<>]*@[^<>]*>$/.test(f) || (f.replace(/^"/, "").lastIndexOf("@") > 0 && !/\s/.test(f)),
  );
  return parts.length > 1 && own.length === parts.length ? parts : [line];
}

/** One line as a person, or the reason it is not one. */
function parseLine(line: string): NewPerson | string {
  const unquote = (s: string) =>
    s
      .trim()
      .replace(/^"((?:[^"]|"")*)"$/, (_, held: string) => held.replaceAll('""', '"'))
      .trim();
  const angled = /^(.*)<([^<>]+)>$/.exec(line);
  let name: string;
  let email: string;
  // Between quotes those are part of the name.
  if (angled && /[<>]/.test((angled[1] ?? "").replace(/^\s*"(?:[^"]|"")*"\s*$/, ""))) return m.lineManyEmails();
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
 * quote inside a quoted field); `raw` keeps the quotes as they are. */
export function splitFields(line: string, raw = false): string[] {
  const fields: string[] = [];
  let field = "";
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quoted) {
      if (c === '"' && line[i + 1] === '"') {
        field += raw ? '""' : '"';
        i++;
      } else if (c === '"') {
        quoted = false;
        if (raw) field += c;
      } else field += c;
    } else if (c === '"' && field.trim() === "") {
      field = raw ? c : "";
      quoted = true;
    } else if (c === "," || c === ";" || c === "\t") {
      fields.push(field.trim());
      field = "";
    } else field += c;
  }
  fields.push(field.trim());
  return fields;
}

/** What Add people sets on each person after their `201`. */
export type Joining = {
  teams: readonly { id: string; name: string }[];
  workspace?: { id: string; name: string };
  role: AddRole;
};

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

/** A failed step as the callout names it, without the workspace's name where workspaces are not `named`. */
export function joinStepWord(s: JoinStep, named = true): string {
  if (s.kind === "team") return m.joinTeam({ team: s.name });
  if (s.kind === "workspace") return named ? m.joinWorkspace({ workspace: s.name }) : m.joinOnlyWorkspace();
  if (!named) return m.joinOnlyRole({ role: addRoleWord(s.role) });
  return m.joinRole({ role: addRoleWord(s.role), workspace: s.name });
}
