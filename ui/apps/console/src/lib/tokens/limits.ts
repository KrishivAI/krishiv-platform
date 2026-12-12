// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The token limit both the token form and the sign-in settings read, in a module of its own so that the sign-in page
// does not load the tokens messages.

/** The longest a token may live, in days: the last fixed lifetime offered and the ceiling of the organization's
 * `token.max_days`. */
export const LIFETIME_CEILING = 365;
