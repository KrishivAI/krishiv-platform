// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The new-password floor the setup and invitation forms check before their call. It counts code points, as a person
// counts characters: an emoji or a CJK character outside the BMP is one, not the two UTF-16 units `length` gives.
// The ceiling is the server's (`MAX_PASSWORD_BYTES`, credential/password.rs): UTF-8 bytes. The server checks again
// and answers `400` for one it refuses.

/** The fewest characters a new password has. */
export const MIN_PASSWORD = 12;

/** Whether `password` has fewer than MIN_PASSWORD characters (code points). */
export function tooShort(password: string): boolean {
  return [...password].length < MIN_PASSWORD;
}

/** The most UTF-8 bytes a password has (the server refuses a longer one). */
export const MAX_PASSWORD_BYTES = 1024;

/** Whether `password` has more than MAX_PASSWORD_BYTES bytes in UTF-8. */
export function tooLong(password: string): boolean {
  return new TextEncoder().encode(password).length > MAX_PASSWORD_BYTES;
}
