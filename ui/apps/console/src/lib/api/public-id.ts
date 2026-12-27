// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Records written by the engine name an object by its stored UUID, the lists by its public id: the same 128 bits as a
// prefix and 26 characters (TypeID).

const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const LETTERS = "0123456789abcdefghjkmnpqrstvwxyz";

/** The public id of a stored UUID, such as `cmp_01…`; any other id is returned as it is. */
export function publicId(prefix: string, id: string): string {
  if (!UUID.test(id)) return id;
  let bits = BigInt(`0x${id.replaceAll("-", "")}`);
  let text = "";
  for (let i = 0; i < 26; i++) {
    text = LETTERS[Number(bits & 31n)] + text;
    bits >>= 5n;
  }
  return `${prefix}_${text}`;
}
