// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The route entries of the catalog's platform API (`catalog.md` §11; 0.2 bundle C1, draft): their paths, verbs,
//! audit actions and documents. No handler is mounted yet, so `platformd` does not list them (its `finish` refuses
//! an unmounted entry); [`super::entries`] does, and the module's test builds a route table from them.
//!
//! **Access.** The frame checks only workspace membership (`use` on the workspace); the handlers decide on the
//! securable, as the Iceberg routes do through the gate: a list answers what `visible()` lets the caller see (hidden
//! means absent, X8), a `GET` of an invisible id is the same `404` as a missing one, and `:undrop` and `:purge` are
//! for the securable's owner or a workspace admin (`403` otherwise, `404` when they cannot see it at all).

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Credential, Method, QueryParam, RouteEntry, VersionField};

use super::wire::{
    CatalogItem, CommitItem, DroppedList, LookupAnswer, ObjectItem, ObjectPatch, SchemaItem,
    UndropAnswer, UndropRequest,
};

/// Any member of the workspace; the handler decides on the securable.
const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

const KINDS: &[&str] = &[
    "table",
    "view",
    "function",
    "volume",
    "registered_model",
    "metric_view",
];
const DROPPED_KINDS: &[&str] = &[
    "catalog",
    "schema",
    "table",
    "view",
    "function",
    "volume",
    "registered_model",
    "metric_view",
];

const OBJECTS_QUERY: &[QueryParam] = &[QueryParam::one_of(
    "kind",
    "Only objects of this kind.",
    KINDS,
)];
const LOOKUP_QUERY: &[QueryParam] = &[QueryParam::required(
    "name",
    "The dotted name, `catalog.schema.object` or a prefix of it (§3.2 alias rules).",
)];
const DROPPED_QUERY: &[QueryParam] = &[
    QueryParam::one_of("kind", "Only rows of this kind.", DROPPED_KINDS),
    QueryParam::optional(
        "within",
        "Only the rows dropped inside this dropped schema or catalog id (its tree), else the roots of each drop and \
         the rows dropped alone.",
    ),
];

const NOT_VISIBLE: Answer =
    Answer::empty(404, "No such securable, or the caller cannot see it (X8).");
const UNDROP_404: Answer = Answer::empty(
    404,
    "Not in the trash, past its `purge_after`, or the caller cannot see it.",
);
const UNDROP_409: Answer = Answer::empty(
    409,
    "Its name is taken by a live securable (send `as_name`), or its parent is still in the trash.",
);
const OWNER_ONLY: Answer = Answer::empty(
    403,
    "The caller is neither its owner nor a workspace admin.",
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
.lists(&["name", "id"])
.doc(Doc {
    operation_id: "list_schemas",
    summary: "The schemas of a catalog the caller may see, by name then id.",
    request: None,
    answers: &[
        Answer::json(200, "A page of schemas.", page_of::<SchemaItem>),
        NOT_VISIBLE,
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
        NOT_VISIBLE,
        Answer::empty(412, "The object changed since the version in `If-Match`."),
    ],
});

/// `GET /api/v1/w/{ws}/lookup?name=`.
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
    summary: "A dotted name to the securable's id and kind, with the alias rules.",
    request: None,
    answers: &[
        Answer::json(200, "The securable.", schema::<LookupAnswer>),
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
    summary: "The table's commit log, newest first.",
    request: None,
    answers: &[
        Answer::json(200, "A page of commits.", page_of::<CommitItem>),
        NOT_VISIBLE,
    ],
});

/// `GET /api/v1/w/{ws}/dropped?kind=&within=`.
pub static DROPPED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/dropped",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["dropped_at", "id"])
.query(DROPPED_QUERY)
.doc(Doc {
    operation_id: "list_dropped",
    summary: "Recently deleted: the soft-deleted securables the caller may undrop (owner or workspace admin), \
              newest drop first, before their `purge_after`.",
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
        OWNER_ONLY,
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
        OWNER_ONLY,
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
    summary: "UNDROP of a table, view, function, volume, registered model or metric view; grants come back.",
    request: Some(schema::<UndropRequest>),
    answers: &[
        Answer::json(200, "What came back.", schema::<UndropAnswer>),
        OWNER_ONLY,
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
    summary: "Purges a dropped object now: its rows, grants and (for a managed one) files, through the trash purge \
              and its safety stop. Not undoable.",
    request: None,
    answers: &[
        Answer::empty(204, "Purged."),
        Answer::empty(202, "Held: its folder purge has not emptied it yet; the sweeper finishes it."),
        OWNER_ONLY,
        Answer::empty(404, "Not in the trash, or the caller cannot see it."),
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
    summary: "Purges a dropped schema and the tree dropped with it now. Not undoable.",
    request: None,
    answers: &[
        Answer::empty(204, "Purged."),
        Answer::empty(
            202,
            "Held: a folder purge has not emptied a member yet; the sweeper finishes it.",
        ),
        OWNER_ONLY,
        Answer::empty(404, "Not in the trash, or the caller cannot see it."),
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
    summary: "Purges a dropped catalog and the tree dropped with it now. Not undoable.",
    request: None,
    answers: &[
        Answer::empty(204, "Purged."),
        Answer::empty(
            202,
            "Held: a folder purge has not emptied a member yet; the sweeper finishes it.",
        ),
        OWNER_ONLY,
        Answer::empty(404, "Not in the trash, or the caller cannot see it."),
    ],
});
