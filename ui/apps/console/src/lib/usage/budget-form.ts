// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rules of the budget window: what it may send and what a refused save means.
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/budgetform.ts";
import type { Budget } from "./budget-queries.ts";

type Schemas = components["schemas"];
export type BudgetCreate = Schemas["BudgetCreate"];
type Scope = Schemas["BudgetScopeCreate"];
const MAX_AMOUNT = 5_000_000_000;
const MAX_NAME = 128;

export const createBudget = async (ws: string, made: BudgetCreate) =>
  body(await api.POST("/api/v1/w/{ws}/budgets", { params: { path: { ws } }, body: made }));

export const changeBudget = async (ws: string, budget: string, version: number, patch: Schemas["BudgetPatch"]) =>
  body(
    await api.PATCH("/api/v1/w/{ws}/budgets/{budget}", {
      params: { path: { ws, budget }, header: ifMatch(version) },
      body: patch,
    }),
  );

/** What the window holds, as typed. */
export interface Draft {
  /** `workspace`, `team:<id>`, `compute:<id>` or `tag:<key>`. */
  scope: string;
  tagValue: string;
  name: string;
  unit: "core_hours" | "cost";
  amount: string;
  thresholds: string;
  forecast: boolean;
  anomaly: boolean;
  stops: boolean;
}

export const draftOf = (b?: Budget): Draft => ({
  scope: "workspace",
  tagValue: "",
  name: b?.name ?? "",
  unit: b?.unit === "cost" ? "cost" : "core_hours",
  amount: b ? String(b.amount) : "",
  thresholds: (b?.thresholds ?? [80, 100]).join(", "),
  forecast: b?.forecast ?? true,
  anomaly: b?.anomaly ?? true,
  stops: b?.on_exceeded === "cancel_queries",
});

/** The server's scope of a choice. */
export function scopeOf(d: Pick<Draft, "scope" | "tagValue">): Scope {
  const at = d.scope.indexOf(":");
  const [kind, id] = [d.scope.slice(0, at), d.scope.slice(at + 1)];
  if (kind === "team" || kind === "compute") return { kind, id };
  if (kind === "tag") return { kind, key: id, value: d.tagValue.trim() };
  return { kind: "workspace" };
}

/** A new budget is named after what it counts: `named` is the chosen option's name, and a tag has its value too. */
export function nameFor(d: Draft, named: string): string {
  const scope = scopeOf(d);
  const name = scope.kind === "tag" ? `${scope.key} = ${scope.value}` : named;
  return [...name].slice(0, MAX_NAME).join("").trim();
}

/** `50, 80, 100` as numbers in order, or nothing when the server would refuse it. */
export function thresholdsOf(text: string): number[] | undefined {
  const parts = text.split(/[\s,;]+/).filter(Boolean);
  if (parts.length < 1 || parts.length > 5 || parts.some((p) => !/^\d{1,4}%?$/.test(p))) return undefined;
  const values = parts.map((p) => parseInt(p, 10)).sort((a, b) => a - b);
  if (values.some((v) => v < 1 || v > 1000) || new Set(values).size !== values.length) return undefined;
  return values;
}

/** A whole number from 1 to the server's most, or nothing. */
export function amountOf(text: string): number | undefined {
  const typed = text.trim();
  if (!/^\d{1,10}$/.test(typed)) return undefined;
  const value = Number(typed);
  return value >= 1 && value <= MAX_AMOUNT ? value : undefined;
}

export type Field = "name" | "value" | "amount" | "thresholds";

/** What is wrong with a draft, by field; empty when it can be sent. `named` when the window shows the name. */
export function problems(d: Draft, named: boolean): Partial<Record<Field, string>> {
  const found: Partial<Record<Field, string>> = {};
  const length = [...d.name.trim()].length;
  if (named && length === 0) found.name = m.nameMissing();
  else if (named && length > MAX_NAME) found.name = m.nameLong();
  if (d.scope.startsWith("tag:") && !d.tagValue.trim()) found.value = m.valueMissing();
  if (amountOf(d.amount) === undefined) found.amount = m.amountWrong();
  if (thresholdsOf(d.thresholds) === undefined) found.thresholds = m.thresholdsWrong();
  return found;
}

/** Whether the form offers to stop queries for a scope. Not for a team: no compute has an owner team yet, so a
    team's budget would stop nothing. The server refuses it for a team, a tag and a job. */
export const mayStop = (kind: Scope["kind"]) => kind === "workspace" || kind === "compute";

/** The part of a checked draft that a change may send too. Of a scope that cannot stop queries it says nothing, so a
    change leaves what is stored. */
export const patchOf = (d: Draft, kind: Scope["kind"], name = d.name.trim()) => ({
  name,
  amount: amountOf(d.amount) ?? 0,
  thresholds: thresholdsOf(d.thresholds) ?? [],
  forecast: d.forecast,
  anomaly: d.anomaly,
  ...(mayStop(kind) ? { on_exceeded: d.stops ? ("cancel_queries" as const) : ("alert" as const) } : {}),
});
export function createOf(d: Draft, name: string): BudgetCreate {
  const scope = scopeOf(d);
  return { ...patchOf(d, scope.kind, name), scope, unit: d.unit };
}

/** A server's problem after its field, as the form labels it; a field the form does not have keeps the server's name. */
function named(field: unknown, problem: string): string {
  if (typeof field !== "string" || !field) return problem;
  const labels: Record<string, () => string> = {
    name: m.name,
    scope: m.scope,
    unit: m.unit,
    amount: m.amountHours,
    thresholds: m.thresholds,
    on_exceeded: m.whenUsed,
  };
  const label = labels[field.split(/[.[]/, 1)[0] ?? ""];
  return m.fieldProblem({ field: label ? label() : field, problem });
}

/** Our words for a refused save, and whether newer values are there to load. */
export function refusal(error: unknown, name: string): { text: string; stale: boolean } | undefined {
  if (!(error instanceof ApiError)) return undefined;
  if (error.status === 412) return { text: m.changedMeanwhile(), stale: true };
  if (error.status === 409) return { text: m.nameTaken({ name }), stale: false };
  if (error.status === 403) return { text: m.mayNot(), stale: false };
  if (error.status !== 400) return undefined;
  const details: unknown = error.body?.details;
  const said = Array.isArray(details)
    ? details
        .filter((d: { problem?: unknown }) => typeof d.problem === "string")
        .map((d: { field?: unknown; problem: string }) => named(d.field, d.problem))
    : [];
  return { text: said.length > 0 ? said.join(" ") : error.message, stale: false };
}
