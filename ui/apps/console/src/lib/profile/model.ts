// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// My profile: the person's credentials sorted into the page's sections, their sessions (this one first), and the
// reads the page shares with the stream's invalidation (`["me", <subject>]`).
import { api, ApiError, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { keys } from "#lib/query.ts";

export type Credential = components["schemas"]["Credential"];
export type Session = components["schemas"]["Session"];

/** The page's view of the credentials: unknown kinds (an open value, TA4a.3) are left out. */
export type Sorted = {
  password: Credential | undefined;
  totp: Credential | undefined;
  recovery: Credential | undefined;
  passkeys: Credential[];
};

export function sortCredentials(items: readonly Credential[]): Sorted {
  const out: Sorted = { password: undefined, totp: undefined, recovery: undefined, passkeys: [] };
  for (const c of items) {
    if (c.kind === "passkey") out.passkeys.push(c);
    else if (c.kind === "password") out.password ??= c;
    else if (c.kind === "totp") out.totp ??= c;
    else if (c.kind === "recovery") out.recovery ??= c;
  }
  // Oldest first, ties on the id, so the list never reorders between reads.
  out.passkeys.sort((a, b) => instant(a.created_at) - instant(b.created_at) || cmp(a.id, b.id));
  return out;
}

/** The sessions with this browser's first, then the most recently active. */
export function sortSessions(items: readonly Session[]): Session[] {
  return [...items].sort(
    (a, b) =>
      Number(b.current) - Number(a.current) || instant(b.last_seen_at) - instant(a.last_seen_at) || cmp(a.id, b.id),
  );
}

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
// RFC 3339 allows any offset, so times are compared as instants, not as text; a missing one sorts first.
const instant = (t: string | undefined) => (t === undefined ? 0 : Date.parse(t) || 0);

const LAST_SECOND_STEP = /^(krishiv_)?last_second_step$/i;

/** The `409` of deleting the last second step the organization's sign-in setting needs. */
export function isLastSecondStep(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.status === 409 &&
    (LAST_SECOND_STEP.test(error.errorClass) || LAST_SECOND_STEP.test(error.code))
  );
}

export const credentialsQuery = () => ({
  queryKey: keys.myCredentials(),
  queryFn: async () => body(await api.GET("/api/v1/me/credentials")).items,
});

export const sessionsQuery = () => ({
  queryKey: keys.mySessions(),
  // Every page: a person's sessions are few, and the table must show the one to sign out.
  queryFn: async () => {
    const items: Session[] = [];
    let page_token: string | undefined;
    do {
      const page = body(await api.GET("/api/v1/me/sessions", { params: { query: { page_size: 1000, page_token } } }));
      items.push(...page.items);
      page_token = page.next_page_token;
    } while (page_token);
    return items;
  },
});

/** The events `/me` watches: the audit actions of the `/me` routes, so a name, a theme, a passkey
 * or app added, a password changed, a session ended or "sign out everywhere" in another tab or browser shows here. */
export const ME_EVENTS = [
  "me.update",
  "credential.enrol",
  "credential.update",
  "credential.delete",
  "session.delete",
  "session.revoke_all",
] as const;
