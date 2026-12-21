// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the trust-rule routes
// (`GET|POST /api/v1/org/service-principals/{service_principal}/trust-rules`, `DELETE .../trust-rules/{rule}`) and
// the exchange they serve (`POST /api/v1/auth/token`). Until then the service principal's page has no such section.
// Set this to `true` in the change that mounts the handlers; `src/lib/api/served.test.ts` lists the routes until then.
export const TRUST_RULES_SERVED: boolean = false;
