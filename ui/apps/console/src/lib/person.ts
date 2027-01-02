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

/** The console's other tabs in this browser, which share its session. They hear who was found signed in, never more. */
const tabs = typeof BroadcastChannel === "undefined" ? undefined : new BroadcastChannel("krishiv-person");

/** Tells the other tabs who is signed in now; `null` when a session ended or began, and who it is must be asked. */
export const tellTabs = (id: string | null): void => tabs?.postMessage(id);

/** Calls `heard` when another tab tells of someone other than the person known here. Returns the call that stops it. */
export function onOtherTab(heard: () => void): () => void {
  const told = ({ data }: MessageEvent) => {
    if (data === null || data !== current) heard();
  };
  tabs?.addEventListener("message", told);
  return () => tabs?.removeEventListener("message", told);
}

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
  if (id !== null && current !== id) tellTabs(id);
  current = id;
}

/** Notes that what was read was dropped, as each sign-in and each ended session does: the next person is not known yet. */
export const sessionEnded = (): void => void session++;

/** Says how to read who is signed in. */
export const readPersonBy = (how: () => Promise<unknown>): void => void (read = how);

/**
 * For work of more than one request. The call it returns throws `because` once the session is another one: a request
 * sent then would do, in the next person's name, what the one before asked for. Another tab of the browser may have
 * changed the session unseen, so the server is asked each time; without its answer nothing more is sent either.
 */
export function sameSession(): (because?: unknown) => Promise<void> {
  const mine = session;
  return async (because) => {
    if (session === mine) await read();
    if (session !== mine) throw because ?? new Error("The session ended.");
  };
}

/**
 * The same for work that goes on for as long as a page does: throws once it is another person. One who signs in again
 * is still the same.
 */
export function samePerson(): () => Promise<void> {
  let mine = current;
  return async () => {
    // Made before the first person was known: it is theirs, as what is typed for another one is dropped.
    mine ??= current;
    if (current === mine) await read();
    // That read may be the first to say who it is.
    mine ??= current;
    if (current !== mine) throw new Error("Another person is signed in.");
  };
}
