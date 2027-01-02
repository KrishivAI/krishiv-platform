// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Which parts of the catalog's pages this release's server answers. What a connection's last test found has no route
// yet, and its 404 cannot be told from "not tested yet", so the pages leave that part out and ask nothing. A table of
// an outside database can be looked at but no compute reads it yet, so no page offers to query one. Set each to `true`
// in the change that mounts its routes, and take the routes out of `WAITING` in `src/lib/api/served.test.ts`.

/** `POST /api/v1/w/{ws}/connections/{con}:test` and `GET /api/v1/w/{ws}/connections/{con}/capabilities`. */
export const CONNECTION_TEST_SERVED: boolean = false;
/** `GET /api/v1/w/{ws}/connections/{con}/sessions`. */
export const CONNECTION_SESSIONS_SERVED: boolean = true;
/** `POST /api/v1/w/{ws}/catalogs` with a `connection`: a catalog over an outside database. */
export const FOREIGN_CATALOGS_SERVED: boolean = true;
/** A compute's session reads the tables of an outside database: the Query button on such a table. */
export const FOREIGN_QUERY_SERVED: boolean = false;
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
 */
export const LIVE_CHANGES_SERVED: boolean = false;
