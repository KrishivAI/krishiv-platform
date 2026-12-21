// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Feature flags of the organization: the list's filter and search, a value's word, the fields a change sends, where
// a rule applies, and the reads.
import type { QueryClient } from "@tanstack/svelte-query";
import type { components } from "#lib/api/schema.gen.ts";
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/flags.ts";
import { keys } from "#lib/query.ts";

export type Flag = components["schemas"]["FlagView"];
export type FlagValue = components["schemas"]["FlagValue"];
export type FlagRule = components["schemas"]["FlagRule"];
export type FlagUpdate = components["schemas"]["FlagUpdate"];

/** The subject type `flag`: a rule's change refreshes with it (`live.svelte.ts`). */
export const FLAG_EVENTS = ["flag.update"];

export const STATES = ["all", "active", "archived", "undeclared"] as const;
export type StateFilter = (typeof STATES)[number];

/** A flag's state as the page shows it: one the server no longer declares is neither active nor archived. */
export const stateOf = (f: Flag): Exclude<StateFilter, "all"> =>
  !f.declared ? "undeclared" : f.state === "archived" ? "archived" : "active";

export function stateWord(s: StateFilter): string {
  if (s === "all") return m.stateAll();
  if (s === "active") return m.stateActive();
  if (s === "archived") return m.stateArchived();
  return m.stateUndeclared();
}

/** The flags in the state whose key or description holds the search text (any case, spaces at the ends ignored). */
export function filterFlags(flags: readonly Flag[], search: string, state: StateFilter): Flag[] {
  const q = search.trim().toLocaleLowerCase();
  return flags.filter(
    (f) =>
      (state === "all" || stateOf(f) === state) &&
      (f.key.toLocaleLowerCase().includes(q) || (f.description ?? "").toLocaleLowerCase().includes(q)),
  );
}

/** On, Off, or the variant's own name. */
export const valueWord = (v: FlagValue): string => (v === true ? m.on() : v === false ? m.off() : v);

/** The value where no rule applies: an archived flag is at its declared default. */
export const defaultOf = (f: Flag): FlagValue | null =>
  f.state === "archived" ? (f.declared_default ?? null) : (f.default ?? f.declared_default ?? null);

/** The values a flag can have, in the order a choice lists them. */
export const valuesOf = (f: Flag): FlagValue[] => f.variants ?? [true, false];

/** What a change of the default and the description sends: only what differs, `null` for "as declared", or
 * `undefined` when nothing does. */
export function changes(f: Flag, chosen: FlagValue | null, description: string): FlagUpdate | undefined {
  const text = description.trim();
  const update: FlagUpdate = {
    ...(chosen !== (f.default ?? null) && { default: chosen }),
    ...(text !== (f.description ?? "") && { description: text === "" ? null : text }),
  };
  return Object.keys(update).length > 0 ? update : undefined;
}

/** A field of a form whose flag was read again: what was typed stays, and one left as it was follows the new value,
 * so saving it does not write the old one back. */
export const carried = <T>(typed: T, was: T, is: T): T => (typed === was ? is : typed);

/** A rule's place: the organization, or a workspace by its name (its id when it is not in the list). */
export function placeOf(
  rule: Pick<FlagRule, "scope" | "scope_id">,
  workspaces: readonly { id: string; name: string }[],
) {
  if (rule.scope === "org") return m.wholeOrganization();
  return workspaces.find((w) => w.id === rule.scope_id)?.name ?? rule.scope_id;
}

export const flagsQuery = () => ({
  queryKey: keys.flags(),
  queryFn: async () => body(await api.GET("/api/v1/org/flags")).items,
});

export const flagQuery = (flag: string) => ({
  queryKey: keys.flag(flag),
  queryFn: async () => body(await api.GET("/api/v1/org/flags/{flag}", { params: { path: { flag } } })),
});

/** After a change: the list, the flag and the values every workspace opened here holds are read again. */
export const refreshFlags = (client: QueryClient) =>
  Promise.all([
    client.invalidateQueries({ queryKey: keys.flagAll() }),
    client.invalidateQueries({ predicate: ({ queryKey: k }) => k[0] === "w" && k[2] === "flags" }),
  ]);
