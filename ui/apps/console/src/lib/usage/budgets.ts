// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The rules of the Budgets page: what a form may send, what a refused change means, and how a budget stands. A
// budget alerts, and may stop running queries some minutes after it is used up, so nothing here calls it a limit.
import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/budgets.ts";
import { usageKeys } from "./keys.ts";

type Schemas = components["schemas"];
export type Budget = Schemas["BudgetBody"];
export type BudgetStatus = Schemas["BudgetStatus"];
export type BudgetAlert = Schemas["BudgetAlert"];
export type BudgetCreate = Schemas["BudgetCreate"];
type Scope = Schemas["BudgetScopeCreate"];

/** The scopes the form offers. The server refuses one by job: a task does not say its job for certain. */
export const SCOPES = ["workspace", "team", "compute", "tag"] as const;
export type ScopeKind = (typeof SCOPES)[number];
export const UNITS = ["core_hours", "cost"] as const;
export type Unit = (typeof UNITS)[number];
const MAX_AMOUNT = 5_000_000_000;

/** Every budget the caller may see, by name. */
export const budgetsQuery = (ws: string) => ({
  queryKey: usageKeys.budgets(ws),
  queryFn: async () => {
    const items: Budget[] = [];
    let page_token: string | undefined;
    do {
      const query = { page_size: 1000, page_token };
      const page = body(await api.GET("/api/v1/w/{ws}/budgets", { params: { path: { ws }, query } }));
      items.push(...page.items);
      page_token = page.next_page_token ?? undefined;
    } while (page_token);
    return items;
  },
});

export const budgetStatusQuery = (ws: string, budget: string) => ({
  queryKey: usageKeys.budgetStatus(ws, budget),
  queryFn: async () =>
    body(await api.GET("/api/v1/w/{ws}/budgets/{budget}/status", { params: { path: { ws, budget } } })),
});

export const createBudget = async (ws: string, made: BudgetCreate) =>
  body(await api.POST("/api/v1/w/{ws}/budgets", { params: { path: { ws } }, body: made }));

export const changeBudget = async (ws: string, budget: string, version: number, patch: Schemas["BudgetPatch"]) =>
  body(
    await api.PATCH("/api/v1/w/{ws}/budgets/{budget}", {
      params: { path: { ws, budget }, header: ifMatch(version) },
      body: patch,
    }),
  );

export const deleteBudget = async (ws: string, { id, version }: Budget) => {
  await api.DELETE("/api/v1/w/{ws}/budgets/{budget}", {
    params: { path: { ws, budget: id }, header: ifMatch(version) },
  });
};

/** What the form holds, as typed. */
export interface Draft {
  name: string;
  kind: ScopeKind;
  team: string;
  compute: string;
  tagKey: string;
  tagValue: string;
  unit: Unit;
  amount: string;
  thresholds: string;
  forecast: boolean;
  anomaly: boolean;
  stops: boolean;
}

export function draftOf(b?: Budget): Draft {
  return {
    name: b?.name ?? "",
    kind: "workspace",
    team: "",
    compute: "",
    tagKey: "",
    tagValue: "",
    unit: b?.unit === "cost" ? "cost" : "core_hours",
    amount: b ? String(b.amount) : "",
    thresholds: (b?.thresholds ?? [50, 80, 100]).join(", "),
    forecast: b?.forecast ?? true,
    anomaly: b?.anomaly ?? true,
    stops: b?.on_exceeded === "cancel_queries",
  };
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

export type Field = "name" | "scope" | "amount" | "thresholds";

/** What is wrong with a draft, by field; empty when it can be sent. `made` is false for a change. */
export function problems(d: Draft, made: boolean): Partial<Record<Field, string>> {
  const found: Partial<Record<Field, string>> = {};
  const length = [...d.name.trim()].length;
  if (length === 0) found.name = m.nameMissing();
  else if (length > 128) found.name = m.nameLong();
  if (made && d.kind === "team" && !d.team) found.scope = m.teamMissing();
  if (made && d.kind === "compute" && !d.compute) found.scope = m.computeMissing();
  if (made && d.kind === "tag" && (!d.tagKey || !d.tagValue.trim())) found.scope = m.tagMissing();
  if (amountOf(d.amount) === undefined) found.amount = m.amountWrong();
  if (thresholdsOf(d.thresholds) === undefined) found.thresholds = m.thresholdsWrong();
  return found;
}

function scopeOf(d: Draft): Scope {
  if (d.kind === "team") return { kind: "team", id: d.team };
  if (d.kind === "compute") return { kind: "compute", id: d.compute };
  if (d.kind === "tag") return { kind: "tag", key: d.tagKey, value: d.tagValue.trim() };
  return { kind: "workspace" };
}

/** Whether the form offers to stop queries for a scope. Not for a team: no compute has an owner team yet, so a
    team's budget would stop nothing. The server refuses it for a team, a tag and a job. */
export const mayStop = (kind: Scope["kind"]) => kind === "workspace" || kind === "compute";

/** The part of a checked draft that a change may send too. Of a scope whose choice the form does not offer, it says
    nothing, so a change leaves what is stored. */
export const patchOf = (d: Draft, kind: Scope["kind"] = d.kind) => ({
  name: d.name.trim(),
  amount: amountOf(d.amount) ?? 0,
  thresholds: thresholdsOf(d.thresholds) ?? [],
  forecast: d.forecast,
  anomaly: d.anomaly,
  ...(mayStop(kind) ? { on_exceeded: d.stops ? ("cancel_queries" as const) : ("alert" as const) } : {}),
});
export const createOf = (d: Draft): BudgetCreate => ({ ...patchOf(d), scope: scopeOf(d), unit: d.unit });

/** A server's problem after its field, as the form labels it; a field the form does not have keeps the server's name. */
function named(field: unknown, problem: string): string {
  if (typeof field !== "string" || !field) return problem;
  const labels: Record<string, () => string> = {
    name: m.name,
    scope: m.scope,
    unit: m.unit,
    amount: m.amount,
    thresholds: m.thresholds,
    on_exceeded: m.stops,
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

/** What a budget counts, in words. */
export function scopeText(b: Budget): string {
  const s = b.scope;
  if (s.kind === "workspace") return m.scopeWorkspace();
  if (s.kind === "tag") return m.scopeTagIs({ key: s.key, value: s.value });
  const name = b.scope_name ?? s.id;
  if (s.kind === "team") return m.scopeTeamIs({ name });
  if (s.kind === "compute") return m.scopeComputeIs({ name });
  return m.scopeJobIs({ name });
}

/** An amount in its unit. The server sends no currency, so a cost is a plain number. */
export function amountText(value: number, unit: string, nf: Intl.NumberFormat): string {
  return unit === "cost" ? m.costAmount({ n: nf.format(value) }) : m.coreHoursAmount({ n: nf.format(value) });
}

/** What is spent. The server rounds it down to a whole number, so a zero is anything below one. */
export function spentText(value: number, unit: string, nf: Intl.NumberFormat): string {
  if (value > 0) return amountText(value, unit, nf);
  return unit === "cost" ? m.underOneCost() : m.underOneHour();
}

export type Standing = "over" | "heading" | "under" | "incomplete";

/** How the month stands. Nothing spent is known while a size has no cores or no rate. */
export function standing(b: Budget, s: BudgetStatus): Standing {
  if (s.state !== "ok" || s.spent == null) return "incomplete";
  if (s.spent >= b.amount) return "over";
  return s.forecast != null && s.forecast >= b.amount ? "heading" : "under";
}

/** Rounded down, so that 100 is only said once the amount is reached. Multiplied first: 29 / 100 * 100 is
 * 28.999…, which would say 28. */
export const percentOf = (spent: number, amount: number) => Math.max(0, Math.floor((spent * 100) / amount));

/** An alert in words; a kind newer than this page is named as it is. */
export function alertText(a: BudgetAlert, day: Intl.DateTimeFormat): string {
  if (a.kind === "threshold") return m.alertThreshold({ percent: String(a.threshold ?? "") });
  if (a.kind === "forecast") return m.alertForecast();
  if (a.kind === "anomaly") return a.day ? m.alertAnomalyOn({ day: day.format(new Date(a.day)) }) : m.alertAnomaly();
  if (a.kind === "incomplete") return m.alertIncomplete();
  return a.kind;
}
