// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The `Idempotency-Key` of a write that starts work. When no answer came, the write may have been done, or may still
// run: every next try of the same write sends the same key, so the server does not do it twice. Only its success, or
// another write, starts a new key. A refusal does not: it can be about the try and not the write (the first try still
// runs, too many requests, signed out), and the server frees the key of a write it refused, so the same key is good.
export interface RetryKey {
  /** The headers for the write that `write` describes (its path values and body). */
  headers: (write: unknown) => { "Idempotency-Key": string };
  /** Call once the write is known to be done. */
  done: () => void;
}

export function retryKey(): RetryKey {
  let held: { of: string; key: string } | undefined;
  return {
    headers(write) {
      const of = JSON.stringify(write);
      if (held?.of !== of) held = { of, key: crypto.randomUUID() };
      return { "Idempotency-Key": held.key };
    },
    done() {
      held = undefined;
    },
  };
}
