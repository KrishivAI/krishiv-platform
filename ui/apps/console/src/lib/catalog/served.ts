// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which parts of a connection this release's server answers. The connection itself is served by CR1-6; its test and
// its sessions have no route yet, and their 404 cannot be told from "not tested yet" or from a failure, so the pages
// leave those parts out and ask nothing. Set each to `true` in the change that mounts its routes, and take the
// routes out of `WAITING` in `src/lib/api/served.test.ts`.

/** `POST /api/v1/w/{ws}/connections/{con}:test` and `GET /api/v1/w/{ws}/connections/{con}/capabilities`. */
export const CONNECTION_TEST_SERVED: boolean = false;
/** `GET /api/v1/w/{ws}/connections/{con}/sessions`. */
export const CONNECTION_SESSIONS_SERVED: boolean = false;
