// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Where sign-in returns to: `next` is accepted only as a path of the console's own origin, never another host, a
// protocol-relative address or a page before sign-in.
import { resolve } from "$app/paths";

const BEFORE_SIGN_IN = /^\/(login|setup|invite|enrol)(\/|$|\?)/;

const OTHER_HOST = /^\/[/\\]/;

/**
 * `path` as it resolves on `origin` (dot segments gone, `\` read as `/`), if it is a path of that origin that stays
 * one when navigated to: a resolved path starting `//` is protocol-relative, another host's address (`/.//evil`,
 * `/a/..//evil`). Otherwise undefined.
 */
export function ownPath(path: string, origin: string): string | undefined {
  if (!path.startsWith("/") || OTHER_HOST.test(path)) return undefined;
  let url: URL;
  try {
    url = new URL(path, origin);
  } catch {
    return undefined;
  }
  if (url.origin !== origin || OTHER_HOST.test(url.pathname)) return undefined;
  return url.pathname + url.search + url.hash;
}

/** `next` if it is a path of this origin (ownPath) and not a page before sign-in; otherwise undefined. */
export function safeNext(next: string | null | undefined, origin: string): string | undefined {
  const path = next ? ownPath(next, origin) : undefined;
  return path === undefined || BEFORE_SIGN_IN.test(path) ? undefined : path;
}

/**
 * The sign-in address that comes back to `here` (a path with its query) afterwards. `signedOut`: the person was signed
 * in on this page and is not any more, which the sign-in page says (`session=out`).
 */
export function loginHref(here: string, signedOut = false): string {
  const login = resolve("/(public)/login");
  const next = here === "/" || BEFORE_SIGN_IN.test(here) ? "" : `next=${encodeURIComponent(here)}`;
  const query = [next, signedOut && "session=out"].filter(Boolean).join("&");
  return query ? `${login}?${query}` : login;
}

/**
 * The sign-in address after a restricted session ended during enrolment. With a password the next sign-in lands in
 * the same restricted stage, so the login page says to sign in again (`session=ended`). Under `passkey_only` there
 * is nothing to sign in with yet (rule 3): the page says to open the invitation or reset link again
 * (`session=reopen`).
 */
export function sessionEndedHref(here: string, withPassword = true): string {
  const login = loginHref(here);
  return `${login}${login.includes("?") ? "&" : "?"}session=${withPassword ? "ended" : "reopen"}`;
}

/** The enrolment page of a restricted session, coming back to `here` once a second step is added. */
export function enrolHref(here: string): string {
  const enrol = resolve("/(public)/enrol");
  return here === "/" || BEFORE_SIGN_IN.test(here) ? enrol : `${enrol}?next=${encodeURIComponent(here)}`;
}

/**
 * A console path built at run time: a menu entry whose page ships in a later PR, a path the server sent, a sign-in
 * address with its `next`. It gets the base path as `resolve()` gives it; files that navigate to one say so in
 * their `svelte/no-navigation-without-resolve` exception.
 */
export function consolePath(path: string): string {
  return resolve("/").replace(/\/$/, "") + path;
}

/** Whether `to` is one of the pages before sign-in: the session is over or needs its second step, so the way there is
 *  never stopped to ask about unsaved changes. */
export const leavesSession = (to: { route: { id: string | null } } | null): boolean =>
  !!to?.route.id?.startsWith("/(public)");

const ROUTE_MISSING = /navigation_route_missing/;

/**
 * Opens a console path from code (a palette command, "+ New", a path the server sent). Kit's `goto` refuses a path
 * with no route in this build (a page that ships in a later release, or one a newer server names): that path is
 * loaded from the server instead, which answers it, or shows "not found". Other failures stay with `goto`.
 */
export async function openPath(
  path: string,
  go: (path: string) => Promise<void>,
  load: (path: string) => void = (p) => location.assign(p),
): Promise<void> {
  try {
    await go(path);
  } catch (error) {
    if (error instanceof Error && ROUTE_MISSING.test(error.message)) load(path);
    else throw error;
  }
}

let opening: string | undefined;
/** Whether a page has opened in this tab: before that, the address in the address bar is the one being opened. */
let landed = false;

/**
 * The address a client navigation is opening, set before it starts and cleared when it lands or is stopped (the root
 * layout's `beforeNavigate` and `afterNavigate`), so a chunk that fails to load during it loads that address, not the page
 * being left.
 */
export function setOpening(url: string | undefined): void {
  opening = url;
  if (url === undefined) landed = true;
}

/**
 * The address a missing chunk is needed for: the one being opened, or `here` until the first page is open. Undefined
 * on an open page: the router reads a link's page ahead when the pointer rests on it, and that failing must neither
 * reload the page nor open the link. A click asks for the chunk again.
 */
export function neededFor(here: string): string | undefined {
  return opening ?? (landed ? undefined : here);
}

/** The address being opened, or the current page when no navigation is under way. */
export function openingOr(current: string): string {
  return opening ?? current;
}

let parts = 0;

/** Loads a part of a page that is open already (a tab, a form): its failure is said in its place (Lazy.svelte). */
export async function loadPart<T>(load: () => Promise<T>): Promise<T> {
  parts++;
  try {
    return await load();
  } finally {
    parts--;
  }
}

/** Whether a part of an open page is loading. A reload for its missing chunk would lose what is typed, and loop: the
 * page itself loads, which makes its one reload available again. */
export function partLoading(): boolean {
  return parts > 0;
}
