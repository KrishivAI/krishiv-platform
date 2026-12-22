// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Access requests (`/api/v1/w/{ws}/access-requests`, its approve and its decline) are not answered by the server yet, so
// nothing links to their list. `src/lib/api/served.test.ts` fails when this opens before the routes are served, or
// stays closed after. The request page needs no switch: only a server that takes requests names the item in a refusal.
export const ACCESS_REQUESTS_SERVED: boolean = false;
