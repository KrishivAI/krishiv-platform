// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which parts of the catalog's pages this release's server answers. A connection itself is served by CR1-6; what its
// last test found and its sessions have no route yet, and their 404 cannot be told from "not tested yet" or from a
// failure, so the pages leave those parts out and ask nothing. A test can be asked for, but no part of the data plane
// runs one yet, so the pages do not offer it either. Registering a database needs a catalog that names a connection, which the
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
 * buttons that show what a change would affect.
 */
export const LINEAGE_SERVED: boolean = true;
/** `GET /api/v1/w/{ws}/lineage/used-by`: the "Used by" part of the Lineage tab. */
export const USED_BY_SERVED: boolean = true;

/**
 * `POST /api/v1/w/{ws}/table-loads` and `GET /api/v1/w/{ws}/table-loads/{operation}/preview`: a file loaded into a
 * table. Were it false, "+ New" and a volume's file rows would not lead to Load data, and its address would not be found.
 */
export const TABLE_LOADS_SERVED: boolean = true;

/**
 * Live changes of a PostgreSQL source beyond its watched slots: `:cdc-check`, the drop and "handled" of an orphaned slot,
 * the streams of `/ingest/streams` with their re-sync, and the wizard that makes the pipeline that reads them.
 * The server mounts these routes, but no worker signs in to a source yet and no run reads changes: a check answers 503 and
 * no slot is dropped. Set this to `true` in the change that brings both.
 */
export const LIVE_CHANGES_SERVED: boolean = false;
