// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What sign-in this release's server serves. A page offers only what its flag says, and keeps both paths.
// Recovery codes: `POST /api/v1/auth/totp` takes one as the second step, and they are shown once, after the first
// second step and when made again.
export const RECOVERY_CODES_SERVED: boolean = true;
// The authenticator app: `POST /api/v1/me/credentials/totp:begin|finish` are not mounted and `auth/totp` takes no
// one-time code, so no page offers or promises one.
export const AUTHENTICATOR_APP_SERVED: boolean = false;
