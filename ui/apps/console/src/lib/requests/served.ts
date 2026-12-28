// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The server answers access requests (`/api/v1/w/{ws}/access-requests`, its approve and its decline), so the shares link
// to their list and a refused page offers the form (`offer.ts`). `src/lib/api/served.test.ts` fails when this is open
// and a route is not served.
export const ACCESS_REQUESTS_SERVED: boolean = true;
