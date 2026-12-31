// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console's own address, as the sign-in methods name it (`console_url`). A passkey belongs to that origin: at any
// other one that reaches the same server (`127.0.0.1` for `localhost`, an address by number) the server refuses every
// passkey, so the pages before sign-in and the profile say so and link there instead of offering one.

/**
 * `path` at the console's own address, when the page is open at another one; undefined when it is open at the right
 * one, or when the server names none (an older server) or none that a browser can open.
 */
export function atOwnAddress(
  consoleUrl: string | undefined,
  path: string,
  here: string = location.origin,
): string | undefined {
  if (!consoleUrl || !URL.canParse(consoleUrl)) return undefined;
  const own = new URL(consoleUrl);
  if (own.protocol !== "https:" && own.protocol !== "http:") return undefined;
  return own.origin === here ? undefined : own.origin + path;
}
