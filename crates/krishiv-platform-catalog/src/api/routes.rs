// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The route entries of the catalog's platform API (0.2 bundle C1, draft): their paths, verbs,
//! audit actions and documents. [`super::trash_routes`] mounts the trash's, [`super::branch_routes`] the branches'
//! (bundle C2), [`super::browse`] the others.
//!
//! **Access.** The frame checks only workspace membership (`use` on the workspace); the handlers decide on the
//! securable, as the Iceberg routes do through the gate: a list answers what `visible()` lets the caller see (hidden
//! means absent, X8) and a `GET` of an invisible id is the same `404` as a missing one.
//!
//! **The trash.** `visible()` gives nothing on a row in the trash, so the trash has one rule of its own for all
//! three surfaces: a caller to whom `GET /dropped` does not show a row (who is not its owner, a workspace admin, or
//! the one who dropped it and still holds that right) gets `404` on its `:undrop` and `:purge`, so a `403` never tells
//! that an id exists. `403` is for a caller who sees the row and lacks the further right:
//! - `:undrop` makes a name live in the parent, so for a non-admin it also needs what creating that kind there needs:
//!   the parent's create right and `USE` on the parents (for a catalog, `CREATE CATALOG` on the workspace).
//! - `:purge` ends the period that protects from a wrong `DROP`, so a row with files (every kind but a view, function
//!   or metric view), and a schema or catalog with such a row in the trash under it, is a workspace admin's; a
//!   non-admin purges only rows without files, and owns every row it deletes.

use std::time::Duration;

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::operation::Operation;
use krishiv_platform_api::{Audit, Credential, Method, QueryParam, RouteEntry, VersionField};

use super::wire::{
    AlertEventItem, BranchCreate, BranchItem, CatalogCreate, CatalogItem, CatalogPatch,
    CatalogRefresh, CommitItem, DropAnswer, DroppedList, ForeignTableDetail, ForeignTableList,
    LookupAnswer, Maintenance, MaintenanceUpdate, MuteAnswer, ObjectItem, ObjectPatch, PurgeAnswer,
    RenameRequest, SchemaCreate, SchemaItem, SearchAnswer, TableHealth, TableStats, UndropAnswer,
    UndropRequest, VolumeCreate,
};
use crate::connections::listing::WAITS;

/// Any member of the workspace; the handler decides on the securable.
const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The deadline of a route that may wait until a database outside was read: that wait and a little more.
const LISTING_WITHIN: Duration = Duration::from_secs(WAITS.as_secs() + 3);

const NOT_READ: Answer = Answer::empty(
    409,
    "The database cannot be read now: no data plane runs, or the connection or its secret is gone or changed.",
);

const TOO_MANY: Answer = Answer::empty(
    429,
    "Too many databases are read in this workspace now. Retry-After says when to try again.",
);

const UNREACHED: Answer = Answer::empty(
    503,
    "The database could not be reached or refused the connection's user. The answer says which.",
);

/// The values of `?kind=` for a list of live objects: every kind of the `objects` table.
pub const KINDS: &[&str] = &[
    "table",
    "view",
    "metric_view",
    "materialized_view",
    "streaming_table",
    "function",
    "volume",
    "registered_model",
    "index",
    "model",
    "mcp_service",
    "space",
    "secret",
];
/// The values of `?kind=` for the trash: the containers and every object kind that is not deleted hard
/// ([`HARD_KINDS`](crate::trash::HARD_KINDS)).
pub const DROPPED_KINDS: &[&str] = &[
    "catalog",
    "schema",
    "table",
    "view",
    "metric_view",
    "materialized_view",
    "streaming_table",
    "function",
    "volume",
    "registered_model",
    "index",
];
/// The values of `?kind=` for a lookup: the containers and every object kind.
pub const LOOKUP_KINDS: &[&str] = &[
    "catalog",
    "schema",
    "table",
    "view",
    "metric_view",
    "materialized_view",
    "streaming_table",
    "function",
    "volume",
    "registered_model",
    "index",
    "model",
    "mcp_service",
    "space",
    "secret",
];

const OBJECTS_QUERY: &[QueryParam] = &[QueryParam::one_of(
    "kind",
    "Only objects of this kind.",
    KINDS,
)];
const LOOKUP_QUERY: &[QueryParam] = &[
    QueryParam::required(
        "name",
        "The dotted name as SQL writes it, one to three parts: `catalog.schema.object` or a prefix of it, a part that \
         is not a plain identifier in backquotes (a backquote in it doubled). The alias rules of names apply.",
    ),
    QueryParam::one_of(
        "kind",
        "Only a securable of this kind; without it, every one of that name.",
        LOOKUP_KINDS,
    ),
];
const SEARCH_QUERY: &[QueryParam] = &[
    QueryParam::required(
        "q",
        "A part of a name, upper and lower case alike. With dots, one to three parts: the last is looked for in the \
         name itself and the ones before it in the names of its schema and catalog. A last part that is empty \
         (`sales.`) finds everything directly in what the others match.",
    ),
    QueryParam::one_of("kind", "Only securables of this kind.", LOOKUP_KINDS),
    QueryParam::integer(
        "page_size",
        "The most securables to answer.",
        1,
        krishiv_platform_types::MAX_PAGE_SIZE,
        krishiv_platform_types::DEFAULT_PAGE_SIZE,
    ),
];
/// The filters of `GET /dropped` combine with AND. Without `within`, `parent` and `name` the list is the roots: the
/// securable each drop named, never the rows a `CASCADE` took with it. Each of the three lifts that, so
/// `SHOW TABLES DROPPED IN s` is `kind=table&parent=<s>` and finds the tables that went with `s`.
const DROPPED_QUERY: &[QueryParam] = &[
    QueryParam::one_of("kind", "Only rows of this kind.", DROPPED_KINDS),
    QueryParam::optional(
        "within",
        "Only the rows that went with the drop of this dropped schema or catalog id, at every level under it.",
    ),
    QueryParam::optional(
        "parent",
        "Only the rows directly in this schema or catalog id, live or dropped, however they were dropped.",
    ),
    QueryParam::optional(
        "name",
        "Only rows whose own (last) name part is this, compared as names are, not quoted. Several drops \
         of one name come newest first; `UNDROP` by name takes the first.",
    ),
];

const ALERT_EVENTS_QUERY: &[QueryParam] = &[
    QueryParam::optional(
        "rule",
        "Only the events of this rule id; for a table's freshness and volume rules, the table's id.",
    ),
    QueryParam::one_of(
        "state",
        "Only events that are still open, or only resolved ones.",
        &["open", "resolved"],
    ),
];

const DROP_QUERY: &[QueryParam] = &[QueryParam::one_of(
    "cascade",
    "`true` drops what lies in it with it; without it a catalog or schema with a live child is refused.",
    &["true", "false"],
)];
const SYSTEM_OR_DENIED: Answer = Answer::empty(
    403,
    "The caller sees the securable but may not change it, or it lies in the `system` catalog.",
);
const STALE: Answer = Answer::empty(
    412,
    "The securable changed since the version in `If-Match`.",
);
const BAD_MAINTENANCE: Answer = Answer::empty(
    400,
    "A number is under its floor or over its ceiling, or a key is not one of the settings.",
);
const BAD_COMMENT: Answer = Answer::empty(
    400,
    "The comment is longer than 4,000 characters or holds U+0000.",
);
const DROP_DONE: Answer = Answer::json(200, "What was dropped.", schema::<DropAnswer>);
const NOT_EMPTY: Answer = Answer::empty(
    409,
    "It holds a live child and `cascade=true` was not sent.",
);

const NO_READ: Answer = Answer::empty(403, "The caller sees the table but has no `READ` on it.");
const MUTE_403: Answer = Answer::empty(
    403,
    "The caller sees the table but neither owns it nor has `MANAGE` on it.",
);
const NOT_VISIBLE: Answer = Answer::empty(404, "No such securable, or the caller cannot see it.");
const UNDROP_404: Answer = Answer::empty(
    404,
    "Not in the trash, past its `purge_after` (also after a `:purge`), or not in the caller's `GET /dropped`.",
);
const UNDROP_400: Answer = Answer::empty(
    400,
    "`as_name` is not a name a rename would take (empty, too long, reserved, or the form of an id).",
);
const UNDROP_403: Answer = Answer::empty(
    403,
    "`permission_denied`: the caller sees it in the trash but may not create this kind in its parent. \
     `quota_exceeded`: it and what comes back with it would pass a limit (catalogs per workspace, schemas \
     per catalog, objects per schema).",
);
const UNDROP_409: Answer = Answer::empty(
    409,
    "`conflict`: a live securable has the name (send `as_name`). `not_ready`: its \
     schema or catalog is still in the trash (undrop that first).",
);
const PURGE_403: Answer = Answer::empty(
    403,
    "The caller sees it in the trash but it, or a row under it, has files (a workspace admin's to purge) or another \
     owner.",
);
const PURGE_404: Answer = Answer::empty(
    404,
    "Not in the trash, past its `purge_after`, or not in the caller's `GET /dropped`.",
);
const PURGE_409: Answer = Answer::empty(
    409,
    "`KRISHIV_PURGE_TOO_LARGE`: with the workspace's purges still running it would pass the purge safety stop; the \
     details hold the counts and the limits. Nothing was purged.",
);
const PURGED: Answer = Answer::json(
    202,
    "Gone from the trash for every reader; the sweeper deletes the files and rows.",
    schema::<PurgeAnswer>,
);

/// `GET /api/v1/w/{ws}/catalogs`.
pub static CATALOGS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/catalogs",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_catalogs",
    summary: "The catalogs the caller may `USE`, foreign included (`kind`), by name then id.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of catalogs.",
        page_of::<CatalogItem>,
    )],
});

/// `GET /api/v1/w/{ws}/catalogs/{cat}`.
pub static CATALOG: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/catalogs/{cat}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_catalog",
    summary: "One catalog by id.",
    request: None,
    answers: &[
        Answer::json(200, "The catalog.", schema::<CatalogItem>),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/catalogs/{cat}/schemas`.
pub static SCHEMAS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/catalogs/{cat}/schemas",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.deadline(LISTING_WITHIN)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_schemas",
    summary: "The schemas of a catalog the caller may see, by name then id. A foreign catalog's are read from its \
              database, when that was not done for 5 minutes.",
    request: None,
    answers: &[
        Answer::json(200, "A page of schemas.", page_of::<SchemaItem>),
        NOT_VISIBLE,
        NOT_READ,
        TOO_MANY,
        UNREACHED,
    ],
});

/// `GET /api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables`.
pub static FOREIGN_TABLES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.deadline(LISTING_WITHIN)
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_foreign_tables",
    summary: "The tables and views of a foreign catalog's schema that the caller may see, by name. `{sch}` is the \
              schema's name in the database, percent-encoded. Reads the database when it was not read for 5 minutes.",
    request: None,
    answers: &[
        Answer::json(200, "A page of tables.", schema::<ForeignTableList>),
        Answer::empty(400, "The catalog is not a foreign one."),
        NOT_VISIBLE,
        NOT_READ,
        TOO_MANY,
        UNREACHED,
    ],
});

/// `GET /api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables/{tbl}`.
pub static FOREIGN_TABLE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables/{tbl}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.deadline(LISTING_WITHIN)
.doc(Doc {
    operation_id: "get_foreign_table",
    summary: "One table or view of a foreign catalog, with its columns for a caller who may `READ` it. `{sch}` and \
              `{tbl}` are the names in the database, percent-encoded.",
    request: None,
    answers: &[
        Answer::json(200, "The table.", schema::<ForeignTableDetail>),
        Answer::empty(400, "The catalog is not a foreign one."),
        NOT_VISIBLE,
        NOT_READ,
        TOO_MANY,
        UNREACHED,
    ],
});

/// `GET /api/v1/w/{ws}/schemas/{sch}`.
pub static SCHEMA: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/schemas/{sch}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_schema",
    summary: "One schema by id.",
    request: None,
    answers: &[
        Answer::json(200, "The schema.", schema::<SchemaItem>),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/schemas/{sch}/objects?kind=`.
pub static OBJECTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/schemas/{sch}/objects",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["name", "id"])
.query(OBJECTS_QUERY)
.doc(Doc {
    operation_id: "list_objects",
    summary: "The objects of a schema the caller may see, by name then id.",
    request: None,
    answers: &[
        Answer::json(200, "A page of objects.", page_of::<ObjectItem>),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/objects/{id}`.
pub static OBJECT: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/objects/{id}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_object",
    summary: "One object by id, with its kind's fields.",
    request: None,
    answers: &[
        Answer::json(200, "The object.", schema::<ObjectItem>),
        NOT_VISIBLE,
    ],
});

/// `PATCH /api/v1/w/{ws}/objects/{id}`.
pub static OBJECT_PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/objects/{id}",
    WS_USE,
    Audit::Action("object.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "patch_object",
    summary: "Changes an object's comment; `If-Match` on its version. Needs `MANAGE` on it or ownership.",
    request: Some(schema::<ObjectPatch>),
    answers: &[
        Answer::json(200, "The object after the change.", schema::<ObjectItem>),
        Answer::empty(
            400,
            "The comment is longer than 4,000 characters or holds U+0000.",
        ),
        Answer::empty(
            403,
            "The caller sees the object but has neither `MANAGE` on it nor owns it.",
        ),
        NOT_VISIBLE,
        Answer::empty(412, "The object changed since the version in `If-Match`."),
    ],
});

/// `GET /api/v1/w/{ws}/lookup?name=&kind=`.
pub static LOOKUP: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/lookup",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(LOOKUP_QUERY)
.doc(Doc {
    operation_id: "lookup_name",
    summary: "A dotted name to the ids and kinds of the securables that have it, with the alias rules.",
    request: None,
    answers: &[
        Answer::json(200, "The securables.", schema::<LookupAnswer>),
        Answer::empty(400, "`name` is not one to three dotted parts."),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/search?q=&kind=&page_size=`.
pub static SEARCH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/search",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(SEARCH_QUERY)
.doc(Doc {
    operation_id: "search_names",
    summary: "The securables whose name holds a text: the exact name first, then the names that start with it.",
    request: None,
    answers: &[
        Answer::json(200, "The matches.", schema::<SearchAnswer>),
        Answer::empty(
            400,
            "`q` is empty, too long or more than three dotted parts, or another value is not valid.",
        ),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/tables/{id}/commits`.
pub static TABLE_COMMITS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tables/{id}/commits",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["id"])
.doc(Doc {
    operation_id: "list_table_commits",
    summary: "The table's commit log, newest first. Needs `READ` on the table.",
    request: None,
    answers: &[
        Answer::json(200, "A page of commits.", page_of::<CommitItem>),
        NO_READ,
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/tables/{id}/stats`.
pub static TABLE_STATS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tables/{id}/stats",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["id"])
.doc(Doc {
    operation_id: "get_table_stats",
    summary: "The table's statistics trend: the numbers of each commit that moved the head of `main`, newest first, \
              and its `muted_at`. Needs `READ` on the table, as its commits do.",
    request: None,
    answers: &[
        Answer::json(200, "A page of statistics.", schema::<TableStats>),
        NO_READ,
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/tables/{id}/health`.
pub static TABLE_HEALTH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tables/{id}/health",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_table_health",
    summary: "The table's health: a score of 0 to 100, its grade and the checks behind it, from the table's last \
              commit and metadata. Needs `READ` on the table, as its statistics do.",
    request: None,
    answers: &[
        Answer::json(200, "The table's health.", schema::<TableHealth>),
        NO_READ,
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/tables/{id}/maintenance`.
pub static TABLE_MAINTENANCE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/tables/{id}/maintenance",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_table_maintenance",
    summary: "The table's maintenance settings as they apply, each with where it is set: on the table, on the \
              workspace or by default. Needs `READ` on the table.",
    request: None,
    answers: &[
        Answer::json(200, "The table's settings.", schema::<Maintenance>),
        NO_READ,
        NOT_VISIBLE,
    ],
});

/// `PUT /api/v1/w/{ws}/tables/{id}/maintenance`.
pub static TABLE_MAINTENANCE_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/tables/{id}/maintenance",
    WS_USE,
    Audit::Action("table.maintenance.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "set_table_maintenance",
    summary: "Replaces the table's own maintenance settings; a key left out is inherited from the workspace. \
              `If-Match` on their version. Needs `MANAGE` on the table or ownership.",
    request: Some(schema::<MaintenanceUpdate>),
    answers: &[
        Answer::json(200, "The table's settings after the change.", schema::<Maintenance>),
        BAD_MAINTENANCE,
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        Answer::empty(409, "Krishiv does not clean this table."),
        STALE,
    ],
});

/// `GET /api/v1/w/{ws}/maintenance`.
pub static WORKSPACE_MAINTENANCE: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/maintenance",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "get_workspace_maintenance",
    summary: "The maintenance settings the workspace's tables inherit, each with where it is set.",
    request: None,
    answers: &[
        Answer::json(200, "The workspace's settings.", schema::<Maintenance>),
        Answer::empty(404, "No such workspace, or the caller cannot see it."),
    ],
});

/// `PUT /api/v1/w/{ws}/maintenance`.
pub static WORKSPACE_MAINTENANCE_PUT: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/maintenance",
    WS_USE,
    Audit::Action("workspace.maintenance.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "set_workspace_maintenance",
    summary: "Replaces the workspace's maintenance settings; a key left out is the default again. `If-Match` on \
              their version. For an admin of the workspace.",
    request: Some(schema::<MaintenanceUpdate>),
    answers: &[
        Answer::json(200, "The workspace's settings after the change.", schema::<Maintenance>),
        BAD_MAINTENANCE,
        Answer::empty(403, "The caller is not an admin of the workspace."),
        Answer::empty(404, "No such workspace, or the caller cannot see it."),
        STALE,
    ],
});

/// `GET /api/v1/w/{ws}/alert-events?rule=&state=&page_size=&page_token=`.
pub static ALERT_EVENTS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/alert-events",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["fired_at", "id"])
.query(ALERT_EVENTS_QUERY)
.doc(Doc {
    operation_id: "list_alert_events",
    summary: "What the workspace's alert rules and the tables' freshness and volume rules found, newest first. An event \
              whose subject the caller may not see is in the list without the subject and its figures, with \
              `subject_hidden`; a table's figures need `READ` on it, and no row filter or column mask \
              that applies to the caller. An alert's event is named to who may read the alert.",
    request: None,
    answers: &[
        Answer::json(200, "A page of events.", page_of::<AlertEventItem>),
        NOT_VISIBLE,
    ],
});

/// `PUT /api/v1/w/{ws}/tables/{id}/stats/mute`.
pub static TABLE_MUTE: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/tables/{id}/stats/mute",
    WS_USE,
    Audit::Action("table.stats.mute"),
)
.phase(2)
.doc(Doc {
    operation_id: "mute_table_stats",
    summary: "Mutes the table's freshness and volume alerts: its open events close, and no rule looks at it until it is \
              unmuted. Muting a muted table changes nothing. Needs ownership of the table or `MANAGE` on it.",
    request: None,
    answers: &[
        Answer::json(200, "The table's mute.", schema::<MuteAnswer>),
        MUTE_403,
        NOT_VISIBLE,
    ],
});

/// `DELETE /api/v1/w/{ws}/tables/{id}/stats/mute`.
pub static TABLE_UNMUTE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/tables/{id}/stats/mute",
    WS_USE,
    Audit::Action("table.stats.unmute"),
)
.phase(2)
.doc(Doc {
    operation_id: "unmute_table_stats",
    summary: "Puts a muted table back under the freshness and volume checks. Unmuting a table that is not muted \
              changes nothing. Needs ownership of the table or `MANAGE` on it.",
    request: None,
    answers: &[
        Answer::json(200, "The table's mute.", schema::<MuteAnswer>),
        MUTE_403,
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/dropped?kind=&within=&parent=&name=`.
pub static DROPPED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/dropped",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["dropped_at descending", "id"])
.query(DROPPED_QUERY)
.doc(Doc {
    operation_id: "list_dropped",
    summary: "Recently deleted: the soft-deleted securables the caller owns or dropped, all of them for a workspace \
              admin, newest drop first, before their `purge_after`.",
    request: None,
    answers: &[Answer::json(200, "A page of dropped securables.", schema::<DroppedList>)],
});

/// `POST /api/v1/w/{ws}/catalogs/{cat}:undrop`.
pub static CATALOG_UNDROP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/catalogs/{cat}:undrop",
    WS_USE,
    Audit::Action("catalog.undrop"),
)
.phase(2)
.doc(Doc {
    operation_id: "undrop_catalog",
    summary: "UNDROP of a catalog with the tree dropped with it; grants come back unchanged.",
    request: Some(schema::<UndropRequest>),
    answers: &[
        Answer::json(200, "What came back.", schema::<UndropAnswer>),
        UNDROP_400,
        UNDROP_403,
        UNDROP_404,
        UNDROP_409,
    ],
});

/// `POST /api/v1/w/{ws}/schemas/{sch}:undrop`.
pub static SCHEMA_UNDROP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/schemas/{sch}:undrop",
    WS_USE,
    Audit::Action("schema.undrop"),
)
.phase(2)
.doc(Doc {
    operation_id: "undrop_schema",
    summary: "UNDROP of a schema with the tree dropped with it; grants come back unchanged.",
    request: Some(schema::<UndropRequest>),
    answers: &[
        Answer::json(200, "What came back.", schema::<UndropAnswer>),
        UNDROP_400,
        UNDROP_403,
        UNDROP_404,
        UNDROP_409,
    ],
});

/// `POST /api/v1/w/{ws}/objects/{id}:undrop`.
pub static OBJECT_UNDROP: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/objects/{id}:undrop",
    WS_USE,
    Audit::Action("object.undrop"),
)
.phase(2)
.doc(Doc {
    operation_id: "undrop_object",
    summary: "UNDROP of an object of any kind that has a trash; grants come back unchanged.",
    request: Some(schema::<UndropRequest>),
    answers: &[
        Answer::json(200, "What came back.", schema::<UndropAnswer>),
        UNDROP_400,
        UNDROP_403,
        UNDROP_404,
        UNDROP_409,
    ],
});

/// `POST /api/v1/w/{ws}/objects/{id}:purge`: the journey's "PURGE one" (J17), before the sweeper would.
pub static OBJECT_PURGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/objects/{id}:purge",
    WS_USE,
    Audit::Action("object.purge"),
)
.phase(2)
.doc(Doc {
    operation_id: "purge_object",
    summary: "Purges a dropped object for good, before its period ends: its rows, grants and (for a managed one) \
              files. Not undoable.",
    request: None,
    answers: &[
        PURGED,
        PURGE_403,
        PURGE_404,
        PURGE_409,
    ],
});

/// `POST /api/v1/w/{ws}/schemas/{sch}:purge`.
pub static SCHEMA_PURGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/schemas/{sch}:purge",
    WS_USE,
    Audit::Action("schema.purge"),
)
.phase(2)
.doc(Doc {
    operation_id: "purge_schema",
    summary: "Purges a dropped schema and everything in the trash under it for good, also what was dropped before it. \
              Not undoable.",
    request: None,
    answers: &[
        PURGED,
        PURGE_403,
        PURGE_404,
        PURGE_409,
    ],
});

/// `POST /api/v1/w/{ws}/catalogs/{cat}:purge`.
pub static CATALOG_PURGE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/catalogs/{cat}:purge",
    WS_USE,
    Audit::Action("catalog.purge"),
)
.phase(2)
.doc(Doc {
    operation_id: "purge_catalog",
    summary: "Purges a dropped catalog and everything in the trash under it for good, also what was dropped before it. \
              Not undoable.",
    request: None,
    answers: &[
        PURGED,
        PURGE_403,
        PURGE_404,
        PURGE_409,
    ],
});

const BRANCHES_QUERY: &[QueryParam] = &[QueryParam::optional(
    "table",
    "Only the branches that hold this table, by its id or dotted name: its own and the workspace branches made while it \
     was there.",
)];
const NO_BRANCH: Answer = Answer::empty(404, "No such branch, or the caller cannot see its table.");

/// `POST /api/v1/w/{ws}/branches`.
pub static BRANCH_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/branches",
    WS_USE,
    Audit::Action("branch.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_branch",
    summary: "Creates a zero-copy branch, metadata only. A workspace branch needs `CREATE BRANCH` on the workspace, a \
              table branch `READ` on its table.",
    request: Some(schema::<BranchCreate>),
    answers: &[
        Answer::json(201, "The branch.", schema::<BranchItem>),
        Answer::empty(
            400,
            "A name that is not one (`KRISHIV_NAME_RESERVED`: a reserved one), a `table` that does not go with the \
             scope or is not a managed Iceberg table, or an `expires_at` that is not in the next 90 days.",
        ),
        Answer::empty(
            403,
            "The caller has no `CREATE BRANCH` on the workspace, or sees the table but has no `READ` on it.",
        ),
        Answer::empty(404, "No such table, or the caller cannot see it."),
        Answer::empty(
            409,
            "`KRISHIV_BRANCH_EXISTS`: a live branch has the name. `KRISHIV_TOO_MANY_BRANCHES`: the workspace has 50 \
             live branches.",
        ),
    ],
});

/// `GET /api/v1/w/{ws}/branches?table=`.
pub static BRANCHES: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/branches",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["id"])
.query(BRANCHES_QUERY)
.doc(Doc {
    operation_id: "list_branches",
    summary: "The live and the discarding branches, oldest first; a table branch only when the caller sees its table.",
    request: None,
    answers: &[
        Answer::json(200, "A page of branches.", page_of::<BranchItem>),
        Answer::empty(404, "`table`: no such table, or the caller cannot see it."),
    ],
});

/// `GET /api/v1/w/{ws}/branches/{branch}`.
pub static BRANCH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/branches/{branch}",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.doc(Doc {
    operation_id: "get_branch",
    summary: "One branch, by id or by the name of a live one.",
    request: None,
    answers: &[
        Answer::json(200, "The branch.", schema::<BranchItem>),
        NO_BRANCH,
    ],
});

/// `DELETE /api/v1/w/{ws}/branches/{branch}`.
pub static BRANCH_DISCARD: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/branches/{branch}",
    WS_USE,
    Audit::Action("branch.discard"),
)
.phase(2)
.doc(Doc {
    operation_id: "discard_branch",
    summary: "Discards a branch, by id or by the name of a live one. Its creator or a workspace admin.",
    request: None,
    answers: &[
        Answer::json(
            202,
            "Refused for reads and writes at once; the operation ends when its refs are removed. Sent again by id: \
             the same operation while it is open.",
            schema::<Operation>,
        ),
        Answer::empty(
            403,
            "The caller sees the branch but neither created it nor is a workspace admin.",
        ),
        NO_BRANCH,
    ],
});

/// `PATCH /api/v1/w/{ws}/catalogs/{cat}`.
pub static CATALOG_PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/catalogs/{cat}",
    WS_USE,
    Audit::Action("catalog.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "patch_catalog",
    summary: "Changes a catalog's comment, and which schemas a foreign catalog shows and how it reads; `If-Match` on \
              its version. Needs `MANAGE` on it or ownership, and `CREATE FOREIGN CATALOG` on the connection to show a \
              schema that it does not show yet.",
    request: Some(schema::<CatalogPatch>),
    answers: &[
        Answer::json(200, "The catalog after the change.", schema::<CatalogItem>),
        Answer::empty(400, "The comment or an option is not one the catalog takes."),
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        STALE,
    ],
});

/// `DELETE /api/v1/w/{ws}/catalogs/{cat}`.
pub static CATALOG_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/catalogs/{cat}",
    WS_USE,
    Audit::Action("catalog.drop"),
)
.phase(2)
.versioned(VersionField::Version)
.query(DROP_QUERY)
.doc(Doc {
    operation_id: "drop_catalog",
    summary: "DROP CATALOG: to the trash with what lies in it (a foreign catalog is deleted). Needs `MANAGE` on it.",
    request: None,
    answers: &[DROP_DONE, SYSTEM_OR_DENIED, NOT_VISIBLE, NOT_EMPTY, STALE],
});

/// `POST /api/v1/w/{ws}/catalogs/{cat}/schemas`.
pub static SCHEMA_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/catalogs/{cat}/schemas",
    WS_USE,
    Audit::Action("schema.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_schema",
    summary: "CREATE SCHEMA in a catalog. Needs `CREATE SCHEMA` on the catalog, with `USE` on it.",
    request: Some(schema::<SchemaCreate>),
    answers: &[
        Answer::json(201, "The new schema.", schema::<SchemaItem>),
        Answer::empty(400, "The name or the comment is not one a schema takes."),
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        Answer::empty(409, "A live schema of the catalog has this name."),
    ],
});

/// `POST /api/v1/w/{ws}/schemas/{sch}/volumes`.
pub static VOLUME_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/schemas/{sch}/volumes",
    WS_USE,
    Audit::Action("object.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_volume",
    summary: "CREATE VOLUME in a schema of a managed catalog. Needs `CREATE VOLUME` on the schema, with `USE` on \
              its parents.",
    request: Some(schema::<VolumeCreate>),
    answers: &[
        Answer::json(201, "The new volume.", schema::<ObjectItem>),
        Answer::empty(
            400,
            "The name or the comment is not one a volume takes, or the catalog takes no managed volume.",
        ),
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        Answer::empty(409, "A live volume of the schema has this name."),
    ],
});

/// `PATCH /api/v1/w/{ws}/schemas/{sch}`.
pub static SCHEMA_PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/schemas/{sch}",
    WS_USE,
    Audit::Action("schema.update"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "patch_schema",
    summary: "Changes a schema's comment; `If-Match` on its version. Needs `MANAGE` on it or ownership.",
    request: Some(schema::<ObjectPatch>),
    answers: &[
        Answer::json(200, "The schema after the change.", schema::<SchemaItem>),
        BAD_COMMENT,
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        STALE,
    ],
});

/// `DELETE /api/v1/w/{ws}/schemas/{sch}`.
pub static SCHEMA_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/schemas/{sch}",
    WS_USE,
    Audit::Action("schema.drop"),
)
.phase(2)
.versioned(VersionField::Version)
.query(DROP_QUERY)
.doc(Doc {
    operation_id: "drop_schema",
    summary: "DROP SCHEMA: to the trash, with `cascade=true` what lies in it too. Needs `MANAGE` on it.",
    request: None,
    answers: &[DROP_DONE, SYSTEM_OR_DENIED, NOT_VISIBLE, NOT_EMPTY, STALE],
});

/// `DELETE /api/v1/w/{ws}/objects/{id}`.
pub static OBJECT_DELETE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/objects/{id}",
    WS_USE,
    Audit::Action("object.drop"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "drop_object",
    summary: "DROP of an object: to the trash, or deleted for a kind the trash does not keep and an external table. \
              Needs `MANAGE` on it.",
    request: None,
    answers: &[DROP_DONE, SYSTEM_OR_DENIED, NOT_VISIBLE, STALE],
});

/// `POST /api/v1/w/{ws}/objects/{id}:rename`.
pub static OBJECT_RENAME: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/objects/{id}:rename",
    WS_USE,
    Audit::Action("object.rename"),
)
.phase(2)
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "rename_object",
    summary: "Renames an object, into another schema of its catalog too; its id, grants and edges stay. Needs \
              `MANAGE` on it, and `CREATE` of its kind on the target schema when it moves.",
    request: Some(schema::<RenameRequest>),
    answers: &[
        Answer::json(200, "The object after the rename.", schema::<ObjectItem>),
        Answer::empty(400, "The name is not one an object takes, or the schema is of another catalog."),
        SYSTEM_OR_DENIED,
        NOT_VISIBLE,
        Answer::empty(409, "A live object of the target schema has this name."),
        STALE,
    ],
});

/// `POST /api/v1/w/{ws}/catalogs`.
pub static CATALOG_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/catalogs",
    WS_USE,
    Audit::Action("catalog.create"),
)
.phase(2)
.doc(Doc {
    operation_id: "create_catalog",
    summary: "CREATE CATALOG: a managed catalog, or a foreign one that shows a database of a connection, owned by \
              the caller. Needs `CREATE CATALOG` on the workspace (a workspace admin has it), and for a foreign \
              one `CREATE FOREIGN CATALOG` on the connection too. Making one does not reach the database.",
    request: Some(schema::<CatalogCreate>),
    answers: &[
        Answer::json(201, "The new catalog.", schema::<CatalogItem>),
        Answer::empty(400, "A field is not one a catalog takes, or the connection is none the caller sees."),
        Answer::empty(403, "The caller may not create a catalog in the workspace, or not over the connection."),
        Answer::empty(409, "A live catalog of the workspace has this name."),
    ],
});

/// `POST /api/v1/w/{ws}/catalogs/{cat}:refresh`.
pub static CATALOG_REFRESH: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/catalogs/{cat}:refresh",
    WS_USE,
    Audit::Action("catalog.refresh"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "refresh_catalog",
    summary: "Makes the next look at a foreign catalog read its schemas and tables from the database again, for \
              everybody. Does nothing when the last refresh is under 10 seconds old. Needs `USE` on the catalog.",
    request: None,
    answers: &[
        Answer::json(200, "The catalog's refresh.", schema::<CatalogRefresh>),
        Answer::empty(400, "The catalog is not a foreign one."),
        NOT_VISIBLE,
    ],
});
