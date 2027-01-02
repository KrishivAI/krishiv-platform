// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the secrets routes (`GET|POST /api/v1/w/{ws}/secrets`,
// `PATCH /api/v1/w/{ws}/secrets/{id}`, `POST /api/v1/w/{ws}/secrets/{id}:rotate`). It does, so the workspace's
// settings and the catalog lead to the secrets page; `src/lib/api/served.test.ts` checks that against `openapi.json`.
export const SECRETS_SERVED: boolean = true;
