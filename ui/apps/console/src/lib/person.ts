// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whose typing the console holds in memory. A session that ends keeps the page loaded, so another person may sign in
// over it: what the last one typed is dropped before the new one sees anything (the query client hears who it is: `frame-query.ts`).

/** `undefined` until the first person is known; `null` when the console could not learn who it is. */
let current: string | null | undefined;
const drops: (() => void)[] = [];
/** Reads again who is signed in, and notes it. */
let read: () => Promise<unknown> = () => Promise.resolve();
/** Counts the sessions: one more with each that ends and with each other person. */
let session = 0;

/** Calls `drop` when somebody else signs in. Returns the call that stops it. */
export function onOtherPerson(drop: () => void): () => void {
  drops.push(drop);
  return () => void drops.splice(drops.indexOf(drop), 1);
}

/** Notes who is signed in. `null`: `me` could not be read, so whoever is known next may be another person. */
export function personIs(me: { id: string } | null): void {
  const id = me && me.id;
  if (current !== undefined && current !== id) {
    session++;
    for (const drop of [...drops]) drop();
  }
  current = id;
}

/** Notes that what was read was dropped, as each sign-in and each ended session does: the next person is not known yet. */
export const sessionEnded = (): void => void session++;

/** Says how to read who is signed in. */
export const readPersonBy = (how: () => Promise<unknown>): void => void (read = how);

/**
 * Whom what is sent now is for: the last person known, also after their session ended, so that what they left behind is
 * refused once somebody else has signed in. Every write names them (`api/client.ts`) and the server compares.
 */
export const personKnown = (): string | undefined => current ?? undefined;

/**
 * Reads again who is signed in when that is another one than the console knows, or may be: after a write refused for
 * that, and before the first write of somebody who signed in over this page. Never fails.
 */
export async function readPersonAgain(): Promise<void> {
  if (personKnown() !== undefined) await read().catch(() => undefined);
}

/**
 * For a write that is no mutation of the query client, which opens the sign-in on a `401` by itself: reads who is
 * signed in when `error` is one, and that read opens it.
 */
export function signInAfter(error: unknown): void {
  if ((error as { status?: unknown } | null)?.status === 401) void readPersonAgain();
}

/**
 * For work of more than one request. The call it returns throws `because` once the session is another one here: a
 * request sent then would name the next person, and do for them what the one before asked for. A session another tab of
 * the browser changed is not seen here: the server refuses the write, which still names the one before.
 */
export function sameSession(): (because?: unknown) => Promise<void> {
  const mine = session;
  return (because) =>
    session === mine ? Promise.resolve() : Promise.reject(because ?? new Error("The session ended."));
}

/**
 * The same for work that goes on for as long as a page does: throws once it is another person. One who signs in again
 * is still the same.
 */
export function samePerson(): () => Promise<void> {
  let mine = current;
  return () => {
    // Made before the first person was known: it is theirs, as what is typed for another one is dropped.
    mine ??= current;
    return current === mine ? Promise.resolve() : Promise.reject(new Error("Another person is signed in."));
  };
}
