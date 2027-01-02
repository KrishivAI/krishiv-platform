// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rules of one tag's page: what can take a tag, what the form may send, and what a refusal means.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/tags-assign.ts";
import { type Tag, Unasked } from "./model.ts";

export type TagAssignment = components["schemas"]["TagAssignment"];
export type TagAssignmentBody = components["schemas"]["TagAssignmentBody"];

/** In characters, as the server counts them. */
export const COLUMN_MAX = 255;

/** What can take a tag, with the page's word for each. */
const KINDS: ReadonlyMap<string, () => string> = new Map([
  ["catalog", m.kindCatalog],
  ["foreign_catalog", m.kindForeignCatalog],
  ["schema", m.kindSchema],
  ["table", m.kindTable],
  ["view", m.kindView],
  ["materialized_view", m.kindMaterializedView],
  ["streaming_table", m.kindStreamingTable],
  ["volume", m.kindVolume],
]);
const WITH_COLUMNS: ReadonlySet<string> = new Set(["table", "view", "materialized_view", "streaming_table"]);

export const kindText = (kind: string): string => KINDS.get(kind)?.() ?? kind;

/** An object a tag can go on. */
export interface Target {
  kind: string;
  id: string;
  name: string;
}

/** Of what has a name, what can take a tag. */
export function targets(items: readonly { id: string; kind: string; full_name: string }[]): Target[] {
  return items.filter((i) => KINDS.has(i.kind)).map((i) => ({ kind: i.kind, id: i.id, name: i.full_name }));
}

/** The object of an assignment, which the API gives as `<kind>/<id>`. */
export function targetOf(a: Pick<TagAssignment, "object" | "name">): Target {
  const slash = a.object.indexOf("/");
  const id = a.object.slice(slash + 1);
  return { kind: a.object.slice(0, slash), id, name: a.name ?? id };
}

export const placeText = (name: string, column?: string): string => (column ? m.placeColumn({ column, name }) : name);
export const placeOf = (a: TagAssignment): string => placeText(targetOf(a).name, a.column);

export interface AssignDraft {
  object: string;
  column: string;
  value: string;
}
export type AssignField = keyof AssignDraft | "which";
export type AssignProblems = Partial<Record<AssignField, string>>;

function columnProblem(column: string): string | undefined {
  // eslint-disable-next-line no-control-regex -- the server refuses control characters in a column's name
  if (/[\u0000-\u001f\u007f-\u009f]/.test(column)) return m.columnShape();
  return [...column].length > COLUMN_MAX ? m.columnTooLong() : undefined;
}

/** What is wrong before anything is asked of the server. A value the tag no longer allows counts as not chosen. */
export function assignProblems(d: AssignDraft, tag: Pick<Tag, "allowed_values">): AssignProblems {
  const out: AssignProblems = {};
  if (d.object.trim() === "") out.object = m.objectRequired();
  const column = columnProblem(d.column.trim());
  if (column) out.column = column;
  if (tag.allowed_values.length > 0 && !tag.allowed_values.includes(d.value)) out.value = m.valueRequired();
  return out;
}

/**
 * The one object the form means, or what is wrong with it: a name nothing taggable has, a name of several without a
 * choice, or a column on something that has none.
 */
export function pick(found: readonly Target[], which: string, column: string): Target | AssignProblems {
  const [first] = found;
  if (!first) return { object: m.objectMissing() };
  const one = found.length === 1 ? first : found.find((t) => t.id === which);
  if (!one) return { which: m.whichRequired() };
  return column.trim() !== "" && !WITH_COLUMNS.has(one.kind) ? { column: m.columnNone() } : one;
}

/** `at` is the assignment whose value is changed: its column is sent as stored, since the server does not trim names. */
export function assignBody(
  d: AssignDraft,
  tag: Pick<Tag, "allowed_values">,
  at?: Pick<TagAssignment, "column">,
): TagAssignmentBody {
  const column = at ? (at.column ?? "") : d.column.trim();
  return {
    ...(column === "" ? {} : { column }),
    ...(tag.allowed_values.length > 0 ? { value: d.value } : {}),
  };
}

// A lost answer, or a gateway's error, does not say what the server did with the request.
const lost = (error: unknown): boolean => !(error instanceof ApiError) || error.status >= 500;
const reasonOf = (error: unknown): string => (error instanceof Error ? error.message : "");

/** Why the tag was not put on the data, or its value not changed. */
export function assignRefusal(error: unknown, key: string, place: string): string {
  if (error instanceof Unasked) return error.message;
  if (lost(error)) return m.lostAnswer();
  const status = error instanceof ApiError ? error.status : 0;
  if (status === 403) return m.mayNot({ key, place });
  return status === 404 ? m.gone({ place }) : m.notSaved({ reason: reasonOf(error) });
}

/** Why the tag was not taken off. */
export function removeRefusal(error: unknown, key: string, place: string): string {
  if (error instanceof Unasked) return error.message;
  if (lost(error)) return m.removeLost({ key, place });
  if (error instanceof ApiError && error.status === 403) return m.mayNot({ key, place });
  return m.removeFailed({ key, place, reason: reasonOf(error) });
}
