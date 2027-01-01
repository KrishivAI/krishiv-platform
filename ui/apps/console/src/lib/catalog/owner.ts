// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

// The catalog writes an owner as a bare UUID, and `/me` gives the same person as a public id: `usr_` and the UUID's
// 128 bits in 26 characters of Crockford base 32.

const ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz";
const PUBLIC_ID = /^[a-z]+_([0-7][0-9a-hjkmnp-tv-z]{25})$/;
/** A bare UUID, as the catalog and the audit log write one. */
export const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The UUID of a public id, or the text itself when it is not one. */
export function uuidOf(id: string): string {
  const body = PUBLIC_ID.exec(id)?.[1];
  if (body === undefined) return id;
  let bits = 0n;
  for (const c of body) bits = bits * 32n + BigInt(ALPHABET.indexOf(c));
  const hex = bits.toString(16).padStart(32, "0");
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
}

/** Whether the owner the catalog names is the person signed in. Not while `/me` is not read. */
export function isOwner(owner: string, me: string | undefined): boolean {
  if (me === undefined) return false;
  if (owner === me) return true;
  const mine = uuidOf(me);
  return UUID.test(mine) && uuidOf(owner.toLowerCase()) === mine;
}
