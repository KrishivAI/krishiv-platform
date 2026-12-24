// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Certification (design `platform-0.3-lineage.md` section 4.3, row DC-1): a mark on a table, view, materialized view
//! or streaming table that it is certified or deprecated. Its routes are handled in [`crate::certification_routes`].
//!
//! The row is the truth. The reserved governed tag [`CERTIFICATION_TAG`] only holds a right: `WRITE` on it, with
//! `SELECT` on the object, and only a person may act. The mark is never inherited, carried to a copy or used by a
//! policy.

use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{Audit, Credential, Method, QueryParam, RouteEntry};
use krishiv_platform_types::{ApiError, ErrorCode, PageToken, PrincipalRef, names::name_key};
use serde::{Deserialize, Serialize};

/// The key of the reserved tag whose `WRITE` is the right to certify.
pub const CERTIFICATION_TAG: &str = "krishiv.certification";

/// The prefix of tag keys that only the platform makes.
pub const RESERVED_PREFIX: &str = "krishiv.";

const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

/// The code of a change to a tag whose key is Krishiv's.
pub const TAG_RESERVED: &str = "KRISHIV_TAG_RESERVED";

/// Whether `key` compares as one of Krishiv's own ([`RESERVED_PREFIX`]).
pub(crate) fn is_reserved(key: &str) -> bool {
    name_key(key).starts_with(RESERVED_PREFIX)
}

/// The `409` of a request that would change, assign or remove a reserved tag.
pub(crate) fn reserved() -> ApiError {
    ApiError::new(ErrorCode::Conflict, "This tag is reserved by Krishiv.")
        .with_class(TAG_RESERVED, None)
        .with_hint("Grant WRITE on it to the people who may certify. Certify with …/certification.")
}

/// Whether an object is certified or deprecated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CertificationStatus {
    /// Checked and fit to be used.
    Certified,
    /// Not to be used for new work.
    Deprecated,
}

impl CertificationStatus {
    /// The word a row and a query hold.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Certified => "certified",
            Self::Deprecated => "deprecated",
        }
    }

    /// The status `word` names.
    #[must_use]
    pub fn from_word(word: &str) -> Option<Self> {
        [Self::Certified, Self::Deprecated]
            .into_iter()
            .find(|status| status.word() == word)
    }
}

/// The certification of one object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Certification {
    /// The object's id, the list's second order key.
    pub id: String,
    /// The object, `<kind>/<id>`.
    pub object: String,
    /// The object's full name, as the reader may see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// Certified or deprecated.
    pub status: CertificationStatus,
    /// Why, in the words of whoever set it.
    pub note: String,
    /// The object to use instead, `<kind>/<id>`; absent when none was named, or when the reader may not see it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub replacement: Option<String>,
    /// Who set it.
    pub certified_by: PrincipalRef,
    /// When it was set.
    #[schema(format = DateTime)]
    pub certified_at: String,
    /// When the object first changed after that (its schema, owner or view definition); absent while it has not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, format = DateTime)]
    pub changed_since: Option<String>,
}

/// The body of `PUT /api/v1/w/{ws}/objects/{type}/{id}/certification`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CertificationBody {
    /// Certified or deprecated.
    pub status: CertificationStatus,
    /// Why (1 to 2,000 characters).
    pub note: String,
    /// The object to use instead, `<kind>/<id>`: a table, view, materialized view or streaming table that the caller
    /// sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub replacement: Option<String>,
}

/// One page of `GET /api/v1/w/{ws}/certifications`: only the objects the caller sees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CertificationPage {
    /// The certifications, by when they were set.
    pub items: Vec<Certification>,
    /// The token for the next page; absent on the last, and when `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub next_page_token: Option<PageToken>,
    /// The scan stopped at its bound (1,000 certifications) before the page was full: the list ends here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

const FILTERS: &[QueryParam] = &[
    QueryParam::optional("status", "Only `certified` or only `deprecated` objects."),
    QueryParam::optional(
        "changed",
        "`true`: only objects that changed after they were certified; `false`: only those that did not.",
    ),
];

/// `PUT /api/v1/w/{ws}/objects/{type}/{id}/certification`.
pub static CERTIFICATION_SET: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/objects/{type}/{id}/certification",
    WS_USE,
    Audit::Action("certification.set"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "set_certification",
    summary: "Certifies or deprecates an object; a person only, with `WRITE` on the tag `krishiv.certification` \
              and `SELECT` on the object.",
    request: Some(schema::<CertificationBody>),
    answers: &[Answer::json(
        200,
        "The certification.",
        schema::<Certification>,
    )],
});

/// `DELETE /api/v1/w/{ws}/objects/{type}/{id}/certification`.
pub static CERTIFICATION_REMOVE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/objects/{type}/{id}/certification",
    WS_USE,
    Audit::Action("certification.remove"),
)
.phase(2)
.records_own_denials()
.doc(Doc {
    operation_id: "remove_certification",
    summary: "Removes an object's certification; the same rights as setting it.",
    request: None,
    answers: &[Answer::empty(204, "Removed.")],
});

/// `GET /api/v1/w/{ws}/certifications`.
pub static CERTIFICATIONS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/certifications",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.query(FILTERS)
.lists(&["certified_at", "id"])
.doc(Doc {
    operation_id: "list_certifications",
    summary: "Lists the certifications of the objects the caller sees.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of certifications.",
        schema::<CertificationPage>,
    )],
});

/// The certification routes' entries.
pub(crate) fn entries() -> [&'static RouteEntry; 3] {
    [&CERTIFICATION_SET, &CERTIFICATION_REMOVE, &CERTIFICATIONS]
}
