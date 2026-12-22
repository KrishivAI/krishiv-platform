// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The `Idempotency-Key` of a write that starts work. When no answer came, the write may have been done: the next try
// of the same write sends the same key, so the server does not do it twice. An answer below 500, or another write,
// starts a new key.
import { ApiError } from "./client.ts";

export interface RetryKey {
  /** The headers for the write that `write` describes (its path values and body). */
  headers: (write: unknown) => { "Idempotency-Key": string };
  /** Call with the write's outcome: nothing when it was done, its error otherwise. */
  settle: (error?: unknown) => void;
}

export function retryKey(): RetryKey {
  let held: { of: string; key: string } | undefined;
  return {
    headers(write) {
      const of = JSON.stringify(write);
      if (held?.of !== of) held = { of, key: crypto.randomUUID() };
      return { "Idempotency-Key": held.key };
    },
    settle(error) {
      if (error === undefined || error === null || (error instanceof ApiError && error.status < 500)) held = undefined;
    },
  };
}
