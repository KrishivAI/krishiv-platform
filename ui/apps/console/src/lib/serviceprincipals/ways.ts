// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How a service account signs in, in one line of the list: its tokens, the outside systems it is connected to.
import type { IconName } from "#lib/ui/icons.ts";
import * as m from "#lib/i18n/gen/serviceaccounts.ts";

interface TokenEnds {
  expires_at?: string | null;
  last_used_at?: string | null;
}

export interface Ways {
  text: string;
  icon: IconName;
  /** Its tokens and connections have all ended: it cannot sign in. */
  tone?: "warn";
}

const works = (t: { expires_at?: string | null }, now: number) => !t.expires_at || Date.parse(t.expires_at) > now;

interface Rule {
  name: string;
  /** The outside system alone, where the line has other things to say too. */
  system: string;
  expires_at?: string | null;
}

/**
 * The line of one account. `rules` are its trust rules, `day` writes a date. With tokens and rules both, it is short:
 * the account's page has the dates and the branches.
 */
export function waysLine(
  tokens: readonly TokenEnds[],
  rules: readonly Rule[],
  now: number,
  day: (iso: string) => string,
): Ways {
  const live = tokens.filter((t) => works(t, now));
  const ends = live.flatMap((t) => t.expires_at ?? []).sort((a, b) => Date.parse(a) - Date.parse(b));
  const [next] = ends;
  const open = rules.filter((r) => works(r, now));
  const [first] = open;
  const count = live.length;
  const rule = (name: string) => (open.length === 1 ? name : m.rules({ name, count: open.length - 1 }));
  if (count > 0 && first)
    return {
      text: m.both({ token: count === 1 ? m.token() : m.tokens({ count }), rule: rule(first.system) }),
      icon: "key",
    };
  if (count === 1) return { text: next ? m.tokenUntil({ date: day(next) }) : m.token(), icon: "key" };
  if (count > 1) return { text: next ? m.tokensUntil({ count, date: day(next) }) : m.tokens({ count }), icon: "key" };
  if (first) return { text: rule(first.name), icon: "code" };
  // Nothing works any more: what ended last.
  const [last] = [
    ...tokens.map((t) => ({ at: t.expires_at, text: m.tokenEnded, icon: "key" as const })),
    ...rules.map((r) => ({ at: r.expires_at, text: m.connectionEnded, icon: "code" as const })),
  ].sort((a, b) => Date.parse(b.at ?? "") - Date.parse(a.at ?? ""));
  return last?.at
    ? { text: last.text({ date: day(last.at) }), icon: last.icon, tone: "warn" }
    : { text: m.noWay(), icon: "key" };
}
