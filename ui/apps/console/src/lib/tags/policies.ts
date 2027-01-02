// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rules of a tag's policies: what the form may send, what the server finds wrong, and what a refusal means.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/tag-policies.ts";
import { type Tag, Unasked } from "./model.ts";

export type TagPolicy = components["schemas"]["TagPolicy"];
export type NewTagPolicy = components["schemas"]["NewTagPolicy"];

/** In characters, as the server counts them. */
export const EXPRESSION_MAX = 4000;
export const EXCEPT_MAX = 100;
const BRIEF = 40;

export function kindText(kind: string): string {
  if (kind === "mask") return m.mask();
  return kind === "row_filter" ? m.rowFilter() : kind;
}

/** A policy has no name: its kind and the start of its expression tell its menu from the others. */
export function nameOf(p: Pick<TagPolicy, "kind" | "expression">): string {
  const letters = [...p.expression.replace(/\s+/g, " ").trim()];
  const start = letters.length > BRIEF ? `${letters.slice(0, BRIEF).join("")}…` : letters.join("");
  return `${kindText(p.kind)} ${start}`;
}

export interface PolicyDraft {
  kind: NewTagPolicy["kind"];
  /** Empty for every value. */
  value: string;
  expression: string;
  except: string[];
}
export type PolicyProblems = Partial<Record<"value" | "expression" | "except", string>>;

export function policyProblems(d: PolicyDraft): PolicyProblems {
  const out: PolicyProblems = {};
  if (d.expression.trim() === "") out.expression = m.expressionRequired();
  else if ([...d.expression].length > EXPRESSION_MAX) out.expression = m.expressionTooLong();
  if (d.except.length > EXCEPT_MAX) out.except = m.exceptTooMany();
  return out;
}

/** The expression goes as typed: the server says at which character it is wrong. */
export function policyBody(d: PolicyDraft, tag: Pick<Tag, "allowed_values">): NewTagPolicy {
  return {
    kind: d.kind,
    expression: d.expression,
    ...(tag.allowed_values.length > 0 && d.value !== "" ? { value: d.value } : {}),
    ...(d.except.length > 0 ? { except_teams: [...d.except] } : {}),
  };
}

const FIELDS: ReadonlyMap<unknown, keyof PolicyProblems> = new Map([
  ["value", "value"],
  ["expression", "expression"],
  ["except_teams", "except"],
]);

/** What the server found wrong with a field of the form; empty when it refused for another reason. */
export function foundWrong(error: unknown): PolicyProblems {
  const details: unknown = error instanceof ApiError ? error.body?.details : undefined;
  const out: PolicyProblems = {};
  for (const entry of Array.isArray(details) ? (details as unknown[]) : []) {
    if (typeof entry !== "object" || entry === null) continue;
    const { field, problem } = entry as Record<string, unknown>;
    const at = FIELDS.get(field);
    if (at && typeof problem === "string") out[at] ??= problem;
  }
  return out;
}

// A lost answer, or a gateway's error, does not say what the server did with the request.
const lost = (error: unknown): boolean => !(error instanceof ApiError) || error.status >= 500;
const reasonOf = (error: unknown): string => (error instanceof Error ? error.message : "");

/** Why the policy was not created; empty when a field says it. */
export function createRefusal(error: unknown, key: string): string {
  if (error instanceof Unasked) return error.message;
  if (lost(error)) return m.lostAnswer();
  if (Object.keys(foundWrong(error)).length > 0) return "";
  const status = error instanceof ApiError ? error.status : 0;
  if (status === 403) return m.mayNot({ key });
  return status === 404 ? m.gone({ key }) : m.notSaved({ reason: reasonOf(error) });
}

/** Why the policy was not deleted. */
export function deleteRefusal(error: unknown, key: string): string {
  if (lost(error)) return m.removeLost();
  if (error instanceof ApiError && error.status === 403) return m.mayNot({ key });
  return m.removeFailed({ reason: reasonOf(error) });
}

export function removeText(kind: string, key: string): string {
  if (kind === "mask") return m.removeMask({ key });
  return kind === "row_filter" ? m.removeFilter({ key }) : m.removeOther({ key });
}
