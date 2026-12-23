// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which parts of a connection this release's server answers. The connection itself is served by CR1-6; its test and
// its sessions have no route yet, and their 404 cannot be told from "not tested yet" or from a failure, so the pages
// leave those parts out and ask nothing. Registering a database needs a catalog that names a connection, which the
// server does not take yet, so no page leads to that step. Set each to `true` in the change that mounts its routes, and
// take the routes out of `WAITING` in `src/lib/api/served.test.ts`.

/** `POST /api/v1/w/{ws}/connections/{con}:test` and `GET /api/v1/w/{ws}/connections/{con}/capabilities`. */
export const CONNECTION_TEST_SERVED: boolean = false;
/** `GET /api/v1/w/{ws}/connections/{con}/sessions`. */
export const CONNECTION_SESSIONS_SERVED: boolean = false;
/** `POST /api/v1/w/{ws}/catalogs` with a `connection`: a catalog over an outside database. */
export const FOREIGN_CATALOGS_SERVED: boolean = false;
/**
 * `GET /api/v1/w/{ws}/lineage/graph` and `GET /api/v1/w/{ws}/lineage/impact`: the Lineage tab, and the Rename and Drop
 * buttons that show what a change would affect. Renaming and dropping are served already, but the buttons wait for the
 * notice.
 */
export const LINEAGE_SERVED: boolean = false;
