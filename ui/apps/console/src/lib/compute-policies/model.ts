// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A compute policy as the page reads and edits it: the form's draft and what is wrong with it, what a policy allows in
// words, and the server's refusals in the page's words.
import { ApiError } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { minutesText } from "#lib/computes/model.ts";
import * as m from "#lib/i18n/gen/compute-policies.ts";

export type Policy = components["schemas"]["ComputePolicy"];
/** Every limit, always all of them: a `null` takes a limit away. */
export type Limits = {
  sizes_allowed: string[] | null;
  max_size: string | null;
  idle_min: number | null;
  idle_max: number | null;
  never_allowed: boolean;
  max_computes: number | null;
  profiles_allowed: string[] | null;
};

const PROFILES: readonly (readonly [string, () => string])[] = [
  ["sql", m.profileSql],
  ["notebook", m.profileNotebook],
  ["batch", m.profileBatch],
  ["pipeline", m.profilePipeline],
  ["agent", m.profileAgent],
];
/** A kind of work as the page says it; one this console does not know stays as the server wrote it. */
export const profileWord = (word: string): string => PROFILES.find(([p]) => p === word)?.[1]() ?? word;

/** What the form offers: what there is, then what the policy already holds that is not offered any more. */
export const offered = (known: readonly string[], held: readonly string[] | null | undefined): string[] => [
  ...known,
  ...(held ?? []).filter((x) => !known.includes(x)),
];
export const profilesOffered = (p?: Pick<Policy, "profiles_allowed">): string[] =>
  offered(
    PROFILES.map(([word]) => word),
    p?.profiles_allowed,
  );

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

type Allows = Partial<Limits>;

/** The sizes that may be chosen, smallest first; `undefined` when nothing limits them. `order` is the install's sizes,
 * smallest first: a size must be listed and not above the largest one. A size the install no longer has is left out
 * where the largest size decides, since nothing says how large it is. */
export function sizesLeft(p: Allows, order: readonly string[]): string[] | undefined {
  if (p.sizes_allowed == null && p.max_size == null) return undefined;
  const top = p.max_size == null ? Infinity : order.indexOf(p.max_size);
  const known = order.filter((s, i) => i <= top && (p.sizes_allowed?.includes(s) ?? true));
  return p.max_size == null ? offered(known, p.sizes_allowed) : known;
}

const words = (items: readonly string[], locale?: string) => new Intl.ListFormat(locale).format(items);
const span = (seconds: number) =>
  seconds % 60 === 0 ? minutesText(seconds / 60, true) : m.seconds({ count: seconds });

function sizesRule(p: Allows, order: readonly string[], locale?: string): string {
  // Without the install's sizes the order is not known: say what the policy holds. A `max_size` that a known
  // order lacks allows no size, as on the server.
  if (p.max_size != null && order.length === 0)
    return p.sizes_allowed == null
      ? m.ruleSizesUpTo({ size: p.max_size })
      : m.ruleSizes({ sizes: words(p.sizes_allowed, locale) });
  const left = sizesLeft(p, order);
  if (!left) return m.ruleSizesAny();
  return left.length === 0 ? m.ruleSizesNone() : m.ruleSizes({ sizes: words(left, locale) });
}
function idleRule({ idle_min: min, idle_max: max }: Allows): string {
  if (min != null && max != null)
    return min === max
      ? m.ruleIdleExact({ duration: span(min) })
      : m.ruleIdleBetween({ min: span(min), max: span(max) });
  if (min != null) return m.ruleIdleMin({ min: span(min) });
  if (max != null) return m.ruleIdleMax({ max: span(max) });
  return m.ruleIdleAny();
}
function countRule(count: number | null | undefined): string {
  if (count == null) return m.ruleCountAny();
  return count === 0 ? m.ruleCountNone() : m.ruleCount({ count });
}

/** What a policy allows, one line for each limit. */
export const rules = (p: Allows, order: readonly string[], locale?: string): string[] => [
  sizesRule(p, order, locale),
  idleRule(p),
  p.never_allowed ? m.ruleNeverYes() : m.ruleNeverNo(),
  countRule(p.max_computes),
  p.profiles_allowed == null
    ? m.ruleProfilesAny()
    : m.ruleProfiles({ profiles: words(p.profiles_allowed.map(profileWord), locale) }),
];

/** Why a compute is outside its owner's policy. */
export function breakWord(word: string): string {
  if (word === "size") return m.breaksSize();
  if (word === "profile") return m.breaksProfile();
  if (word === "idle_too_short") return m.breaksShort();
  if (word === "idle_too_long") return m.breaksLong();
  if (word === "never_stops") return m.breaksNever();
  return m.breaksOther({ word });
}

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

/** Why Delete did not happen. */
export function notDone(error: unknown, name: string): string {
  if (!(error instanceof ApiError) || error.status >= 500) return m.lostChange({ name });
  if (error.status === 412) return m.changedTryAgain({ name });
  if (error.status === 403) return m.mayNot();
  return m.notDone({ name, reason: error.message });
}
