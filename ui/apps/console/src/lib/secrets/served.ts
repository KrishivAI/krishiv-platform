// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Whether this release's server answers the secrets routes (`GET|POST /api/v1/w/{ws}/secrets`,
// `PATCH /api/v1/w/{ws}/secrets/{id}`, `POST /api/v1/w/{ws}/secrets/{id}:rotate`). Their shapes are in the API
// (#197) but no handler is mounted yet, so the workspace's settings offer no way to the secrets page. Set this to
// `true` in the change that mounts the handlers; `src/lib/api/served.test.ts` lists the routes until then.
export const SECRETS_SERVED: boolean = false;
