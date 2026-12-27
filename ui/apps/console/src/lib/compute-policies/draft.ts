// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The form's draft of a compute policy, what is wrong with it, and the server's refusals in the page's words.
import { ApiError } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/compute-policies.ts";
import type { Limits, Policy } from "./model.ts";

export type Draft = {
  onlySizes: boolean;
  sizes: string[];
  maxSize: string;
  /** Minutes, as typed. */
  idleMin: string;
  idleMax: string;
  never: boolean;
  count: string;
  onlyProfiles: boolean;
  profiles: string[];
};
export type Field = "who" | "sizes" | "idleMin" | "idleMax" | "count" | "profiles";

const typed = (seconds: number | null | undefined) => (seconds == null ? "" : String(seconds / 60));

export const draftOf = (p?: Policy): Draft => ({
  onlySizes: p?.sizes_allowed != null,
  sizes: [...(p?.sizes_allowed ?? [])],
  maxSize: p?.max_size ?? "",
  idleMin: typed(p?.idle_min),
  idleMax: typed(p?.idle_max),
  never: p?.never_allowed ?? false,
  count: p?.max_computes == null ? "" : String(p.max_computes),
  onlyProfiles: p?.profiles_allowed != null,
  profiles: [...(p?.profiles_allowed ?? [])],
});

/** The largest number the server holds. */
const MOST = 2_147_483_647;

/** Whole seconds from typed minutes; `null` for an empty field, `undefined` for what is no such number. */
function secondsOf(text: string): number | null | undefined {
  const t = text.trim();
  if (t === "") return null;
  const seconds = /^\d+(\.\d+)?$/.test(t) ? Math.round(Number(t) * 60) : 0;
  return seconds >= 1 && seconds <= MOST ? seconds : undefined;
}
function countOf(text: string): number | null | undefined {
  const t = text.trim();
  if (t === "") return null;
  return /^\d+$/.test(t) && Number(t) <= MOST ? Number(t) : undefined;
}

export function problems(d: Draft): Partial<Record<Field, string>> {
  const wrong: Partial<Record<Field, string>> = {};
  if (d.onlySizes && d.sizes.length === 0) wrong.sizes = m.sizesRequired();
  if (d.onlyProfiles && d.profiles.length === 0) wrong.profiles = m.profilesRequired();
  const [min, max] = [secondsOf(d.idleMin), secondsOf(d.idleMax)];
  if (min === undefined) wrong.idleMin = m.idleWrong();
  if (max === undefined) wrong.idleMax = m.idleWrong();
  if (min != null && max != null && min > max) wrong.idleMax = m.idleOrder();
  if (countOf(d.count) === undefined) wrong.count = m.countWrong();
  return wrong;
}

/** The limits a draft asks for; a field that is wrong counts as empty, so the preview can follow the typing. */
export const limitsOf = (d: Draft): Limits => ({
  sizes_allowed: d.onlySizes ? [...d.sizes] : null,
  max_size: d.maxSize || null,
  idle_min: secondsOf(d.idleMin) ?? null,
  idle_max: secondsOf(d.idleMax) ?? null,
  never_allowed: d.never,
  max_computes: countOf(d.count) ?? null,
  profiles_allowed: d.onlyProfiles ? [...d.profiles] : null,
});

/** Why the form was not saved; `stale` when the policy changed since it was opened. */
export function refusal(error: unknown, isNew: boolean, name: string): { text: string; stale: boolean } {
  const say = (text: string) => ({ text, stale: false });
  // A lost answer, or a gateway's error, does not say what the server did with the request.
  if (!(error instanceof ApiError) || error.status >= 500) return say(isNew ? m.lostCreate() : m.lostChange({ name }));
  if (error.status === 412) return { text: m.changedMeanwhile({ name }), stale: true };
  if (error.status === 409 && isNew) return say(m.taken({ name }));
  if (error.status === 403) return say(m.mayNot());
  if (error.status === 404 && !isNew) return say(m.gone({ name }));
  return say(m.notSaved({ reason: error.message }));
}
