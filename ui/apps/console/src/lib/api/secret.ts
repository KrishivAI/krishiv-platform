// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// A mutation whose variables or answer carry a secret (a password, a token's secret, recovery codes, an authenticator
// key, a one-use link) keeps none of it once the page has copied what it shows: TanStack keeps a mutation's
// `variables` and `data` until `reset()`, and the mutation itself for `gcTime` after its last observer goes. So such
// a mutation spreads SECRET into its options and calls `reset()` in `onSuccess` (after the copy) and `onError`
// (after the refusal is copied to the page), and the page empties its own state when the dialog showing it closes.

/** `gcTime: 0`: the mutation leaves the cache as soon as no observer holds it. */
export const SECRET = { gcTime: 0 } as const;
