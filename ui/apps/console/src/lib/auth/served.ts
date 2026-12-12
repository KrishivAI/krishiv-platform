// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// What sign-in this release's server serves. In 0.1 the one-time code routes (`POST /api/v1/auth/totp`, which also
// takes the recovery codes, and `POST /api/v1/me/credentials/totp:begin|finish`) are not mounted, so the console
// offers no one-time code, shows no recovery codes and promises none: a passkey is the second step, and a lost one
// is replaced through `krishiv admin init --recover` on the machine (a recovery link, `/setup/{code}`). Set this to
// `true` in the release that mounts them; the pages keep both paths.
export const ONE_TIME_CODES_SERVED: boolean = false;
