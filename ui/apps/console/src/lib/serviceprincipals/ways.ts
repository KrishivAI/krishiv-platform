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
  /** Its only tokens have ended: it cannot sign in. */
  tone?: "warn";
}

/** "30 March", and the year when it is another one. */
export function dayText(iso: string, now: number, locale: string, timeZone: string | undefined): string {
  const year = new Intl.DateTimeFormat("en", { timeZone, year: "numeric" });
  const other = year.format(Date.parse(iso)) !== year.format(now);
  return new Intl.DateTimeFormat(locale, {
    timeZone,
    day: "numeric",
    month: "long",
    ...(other && { year: "numeric" }),
  }).format(Date.parse(iso));
}

const works = (t: TokenEnds, now: number) => !t.expires_at || Date.parse(t.expires_at) > now;

/** The last time any of them signed it in. */
export function lastUsedAt(ways: readonly { last_used_at?: string | null }[]): string | undefined {
  let last: string | undefined;
  for (const { last_used_at: at } of ways) if (at && (!last || Date.parse(at) > Date.parse(last))) last = at;
  return last;
}

/**
 * The line of one account. `rules` are the names of its trust rules, `day` writes a date.
 */
export function waysLine(
  tokens: readonly TokenEnds[],
  rules: readonly string[],
  now: number,
  day: (iso: string) => string,
): Ways {
  const live = tokens.filter((t) => works(t, now));
  const ends = live.flatMap((t) => t.expires_at ?? []).sort((a, b) => Date.parse(a) - Date.parse(b));
  const [next] = ends;
  const token =
    live.length === 0
      ? undefined
      : live.length === 1
        ? next
          ? m.tokenUntil({ date: day(next) })
          : m.token()
        : next
          ? m.tokensUntil({ count: live.length, date: day(next) })
          : m.tokens({ count: live.length });
  const [first] = rules;
  const rule =
    first === undefined ? undefined : rules.length === 1 ? first : m.rules({ name: first, count: rules.length - 1 });
  if (token && rule) return { text: m.both({ token, rule }), icon: "key" };
  if (token) return { text: token, icon: "key" };
  if (rule) return { text: rule, icon: "code" };
  const ended = tokens
    .flatMap((t) => t.expires_at ?? [])
    .sort((a, b) => Date.parse(a) - Date.parse(b))
    .at(-1);
  return ended
    ? { text: m.tokenEnded({ date: day(ended) }), icon: "key", tone: "warn" }
    : { text: m.noWay(), icon: "key" };
}
