// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The generator's rules (`api.md` section 4), on a table of test entries. That the committed `openapi.json` and
//! `openapi.internal.json` are current is `platformd`'s `tests/openapi.rs`, over the table it assembles from the
//! frame and every module.

use axum::response::IntoResponse as _;
use krishiv_platform_api::openapi::{
    Answer, Doc, OPEN_MARK, QueryParam, Surface, document, page_of, schema,
};
use krishiv_platform_api::{
    Audit, Credential, Method, OwnErrors, RouteEntry, RouteTable, VersionField, VersionInfo,
    frame_entries,
};
use krishiv_platform_types::JobId;
use serde_json::Value;

static RUN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:run",
    Credential::Needs {
        verb: "run",
        resource_kind: "job",
    },
    Audit::Action("job.run"),
)
.doc(Doc {
    operation_id: "run_job",
    summary: "Starts a run of a job.",
    request: None,
    answers: &[Answer::json(
        202,
        "The run's operation.",
        schema::<VersionInfo>,
    )],
});

static LIST: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/jobs",
    Credential::Needs {
        verb: "read",
        resource_kind: "job",
    },
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "list_jobs",
    summary: "The jobs.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<JobId>)],
});

static SEARCH: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/searches",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.lists(&["id"])
.query(&[
    QueryParam::required("q", "A prefix of the name."),
    QueryParam::one_of("state", "Only jobs in this state.", &["active", "paused"]),
])
.doc(Doc {
    operation_id: "search_jobs",
    summary: "Jobs by name.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<JobId>)],
});

static CLASHING_QUERY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/notes",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.lists(&["id"])
.query(&[
    QueryParam::optional("ws", "The path's name again."),
    QueryParam::optional("page_size", "The paging one."),
    QueryParam::optional("kind", "Once."),
    QueryParam::optional("kind", "Twice."),
    QueryParam::optional("Kind", "Not snake_case."),
])
.doc(Doc {
    operation_id: "list_notes",
    summary: "Notes.",
    request: None,
    answers: &[Answer::json(200, "One page.", page_of::<JobId>)],
});

static PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/jobs/{job}",
    Credential::Needs {
        verb: "manage",
        resource_kind: "job",
    },
    Audit::Action("job.update"),
)
.versioned(VersionField::Version)
.deprecated("0.1.0", "2026-12-18", Some("2027-12-31"))
.preview()
.doc(Doc {
    operation_id: "update_job",
    summary: "Changes a job.",
    request: Some(schema::<VersionInfo>),
    answers: &[Answer::json(200, "The job.", schema::<VersionInfo>)],
});

/// A change that needs the version it is based on.
static NEEDS_VERSION: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/plan",
    Credential::Public,
    Audit::Action("job.update"),
)
.versioned(VersionField::Version)
.needs_version()
.doc(Doc {
    operation_id: "replace_plan",
    summary: "Replaces the plan.",
    request: Some(schema::<VersionInfo>),
    answers: &[Answer::json(200, "The plan.", schema::<VersionInfo>)],
});

/// An action on a resource that needs its version and answers with an operation.
static ACTION_NEEDS_VERSION: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/plan:run",
    Credential::Public,
    Audit::Action("job.update"),
)
.versioned(VersionField::Version)
.needs_version()
.doc(Doc {
    operation_id: "run_plan",
    summary: "Runs the plan.",
    request: None,
    answers: &[Answer::json(202, "The operation.", schema::<VersionInfo>)],
});

static UNDOCUMENTED: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/teams",
    Credential::Public,
    Audit::ReadNotRecorded,
);

static SAME_ID: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/runs",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "list_jobs",
    summary: "Twice.",
    request: None,
    answers: &[Answer::empty(204, "Nothing.")],
});

fn test_document() -> Result<Value, String> {
    let table = RouteTable::new(vec![&RUN, &LIST, &PATCH]).map_err(|p| format!("{p:?}"))?;
    document(&table, Surface::Public).map_err(|p| format!("{p:?}"))
}

#[test]
fn an_action_is_listed_in_its_public_form() -> Result<(), String> {
    let doc = test_document()?;
    let paths = doc["paths"].as_object().ok_or("no paths")?;
    assert!(
        paths.contains_key("/api/v1/w/{ws}/jobs/{job}:run"),
        "{:?}",
        paths.keys()
    );
    assert!(
        paths.keys().all(|p| !p.contains("/-/")),
        "{:?}",
        paths.keys()
    );
    let run = &doc["paths"]["/api/v1/w/{ws}/jobs/{job}:run"]["post"];
    assert_eq!(run["operationId"], "run_job");
    let names: Vec<&str> = run["parameters"]
        .as_array()
        .ok_or("no parameters")?
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(names, ["ws", "job", "Idempotency-Key", "X-Krishiv-Csrf"]);
    assert_eq!(
        run["responses"]["default"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ErrorEnvelope"
    );
    Ok(())
}

/// Every enum is open (`api.md` section 4 rule 1): in an answer `anyOf` the known values and any string, with the
/// marker, so a client that validates an answer accepts a code added later; in a request the closed `enum` with
/// the marker, as the server refuses a value it does not know.
#[test]
fn every_enum_is_open() -> Result<(), String> {
    let doc = test_document()?;
    let code = &doc["components"]["schemas"]["ErrorCode"];
    assert_eq!(code[OPEN_MARK], true, "{code}");
    assert_eq!(code.get("enum"), None, "{code}");
    assert!(code["description"].is_string(), "{code}");
    assert!(
        code["anyOf"][0]["enum"]
            .as_array()
            .is_some_and(|v| v.iter().any(|c| c == "not_found")),
        "{code}"
    );
    assert_eq!(code["anyOf"][0]["type"], "string", "{code}");
    assert_eq!(
        code["anyOf"][1],
        serde_json::json!({"type": "string"}),
        "{code}"
    );
    // Every `enum` is the known-values branch of an open `anyOf`, or a request's closed `enum` with the marker.
    fn walk(value: &Value, open_branch: bool, closed: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                let opens = map.get(OPEN_MARK) == Some(&Value::Bool(true));
                if map.contains_key("enum") && !open_branch && !opens {
                    closed.push(value.to_string());
                }
                for (key, child) in map {
                    match (key.as_str(), child) {
                        ("anyOf", Value::Array(branches)) if opens => {
                            for (i, branch) in branches.iter().enumerate() {
                                walk(branch, i == 0, closed);
                            }
                        }
                        _ => walk(child, false, closed),
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, false, closed)),
            _ => {}
        }
    }
    let mut closed = Vec::new();
    walk(&doc, false, &mut closed);
    assert!(closed.is_empty(), "{closed:?}");
    Ok(())
}

static BEGIN: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:begin",
    Credential::Public,
    Audit::Action("job.begin"),
)
.optional_body()
.doc(Doc {
    operation_id: "begin_job",
    summary: "Begins, with an optional body.",
    request: Some(schema::<VersionInfo>),
    answers: &[Answer::empty(204, "Begun.")],
});

static BODILESS_OPTIONAL: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/jobs/{job}:end",
    Credential::Public,
    Audit::Action("job.end"),
)
.optional_body()
.doc(Doc {
    operation_id: "end_job",
    summary: "Marked optional without a body.",
    request: None,
    answers: &[Answer::empty(204, "Ended.")],
});

/// A route whose body may be left out says so.
#[test]
fn an_optional_body_is_not_required() -> Result<(), String> {
    let table = RouteTable::new(vec![&BEGIN, &PATCH]).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let begin = &doc["paths"]["/api/v1/w/{ws}/jobs/{job}:begin"]["post"]["requestBody"];
    assert_eq!(begin["required"], false, "{begin}");
    assert_eq!(
        begin["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/VersionInfo"
    );
    let patch = &doc["paths"]["/api/v1/w/{ws}/jobs/{job}"]["patch"]["requestBody"];
    assert_eq!(patch["required"], true, "{patch}");
    let table = RouteTable::new(vec![&BODILESS_OPTIONAL]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(
        texts,
        ["POST /api/v1/w/{ws}/jobs/{job}:end: an optional body needs a request schema"]
    );
    Ok(())
}

#[test]
fn compatibility_marks_and_version_headers_come_from_the_entry() -> Result<(), String> {
    let doc = test_document()?;
    let patch = &doc["paths"]["/api/v1/w/{ws}/jobs/{job}"]["patch"];
    assert_eq!(patch["deprecated"], true);
    assert_eq!(patch["x-krishiv-sunset"], "2027-12-31");
    assert_eq!(patch["x-krishiv-deprecated-since"], "0.1.0");
    assert_eq!(patch["x-krishiv-stability"], "preview");
    let headers: Vec<&str> = patch["parameters"]
        .as_array()
        .ok_or("no parameters")?
        .iter()
        .filter(|p| p["in"] == "header")
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(headers, ["If-Match", "X-Krishiv-Csrf"]);
    assert!(patch["responses"]["200"]["headers"]["ETag"].is_object());
    assert!(patch["responses"]["200"]["headers"]["X-Request-Id"].is_object());
    assert!(patch["requestBody"]["required"] == true);
    Ok(())
}

#[test]
fn if_match_is_required_where_the_entry_needs_it() -> Result<(), String> {
    let table = RouteTable::new(vec![&PATCH, &NEEDS_VERSION, &ACTION_NEEDS_VERSION])
        .map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    for (path, method, required, says) in [
        (
            "/api/v1/w/{ws}/jobs/{job}",
            "patch",
            false,
            "the last write wins",
        ),
        ("/api/v1/w/{ws}/plan", "put", true, "the change is refused"),
        (
            "/api/v1/w/{ws}/plan:run",
            "post",
            true,
            "the change is refused",
        ),
    ] {
        let parameters = &doc["paths"][path][method]["parameters"];
        let if_match = parameters
            .as_array()
            .and_then(|all| all.iter().find(|p| p["name"] == "If-Match"))
            .ok_or("no If-Match")?;
        assert_eq!(if_match["required"], required, "{if_match}");
        let text = if_match["description"].as_str().unwrap_or_default();
        assert!(text.contains(says), "{text}");
    }
    let answered = &doc["paths"]["/api/v1/w/{ws}/plan:run"]["post"]["responses"]["202"];
    assert!(answered["headers"]["X-Request-Id"].is_object());
    assert!(
        answered["headers"]["ETag"].is_null(),
        "an operation's answer"
    );
    Ok(())
}

#[test]
fn a_page_is_items_and_a_token() -> Result<(), String> {
    let doc = test_document()?;
    let page = &doc["paths"]["/api/v1/w/{ws}/jobs"]["get"]["responses"]["200"]["content"]["application/json"]
        ["schema"];
    assert_eq!(page["properties"]["items"]["type"], "array", "{page}");
    assert!(
        page["properties"].get("next_page_token").is_some(),
        "{page}"
    );
    assert_eq!(page["required"], serde_json::json!(["items"]), "{page}");
    Ok(())
}

#[test]
fn query_parameters_are_shown_after_the_path_and_paging_ones() -> Result<(), String> {
    let table = RouteTable::new(vec![&SEARCH]).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let params = doc["paths"]["/api/v1/w/{ws}/searches"]["get"]["parameters"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let names: Vec<&str> = params.iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(
        names,
        ["ws", "page_size", "page_token", "q", "state"],
        "{params:?}"
    );
    assert_eq!(params[3]["in"], "query");
    assert_eq!(params[3]["required"], true);
    assert_eq!(params[3]["schema"], serde_json::json!({"type": "string"}));
    assert_eq!(params[4]["required"], false);
    // A query parameter is a request: the closed list with the mark (the server refuses another value).
    assert_eq!(
        params[4]["schema"]["enum"],
        serde_json::json!(["active", "paused"])
    );
    assert_eq!(params[4]["schema"].get("anyOf"), None);
    assert_eq!(params[4]["schema"][OPEN_MARK], true);
    Ok(())
}

#[test]
fn a_query_parameter_with_a_taken_or_bad_name_is_refused() -> Result<(), String> {
    let table = RouteTable::new(vec![&CLASHING_QUERY]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), 4, "{texts:?}");
    for (text, name) in texts.iter().zip(["ws", "page_size", "kind", "Kind"]) {
        assert!(
            text.contains(&format!("query parameter `{name}`")),
            "{texts:?}"
        );
    }
    Ok(())
}

#[test]
fn an_undocumented_entry_and_a_repeated_operation_id_are_refused() -> Result<(), String> {
    let table =
        RouteTable::new(vec![&LIST, &UNDOCUMENTED, &SAME_ID]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[0].contains("/teams") && texts[0].contains("needs a `Doc`"),
        "{texts:?}"
    );
    assert!(
        texts[1].contains("/runs") && texts[1].contains("used twice"),
        "{texts:?}"
    );
    Ok(())
}

/// Two types of one schema name, as two modules would each have a `Summary`.
mod first {
    #[derive(utoipa::ToSchema)]
    #[expect(
        dead_code,
        reason = "only its schema is written, the value is never built"
    )]
    pub(crate) struct Summary {
        name: String,
    }
}

mod second {
    #[derive(utoipa::ToSchema)]
    #[expect(
        dead_code,
        reason = "only its schema is written, the value is never built"
    )]
    pub(crate) struct Summary {
        count: i64,
    }
}

static FIRST_SUMMARY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/summary",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "get_summary",
    summary: "One summary.",
    request: None,
    answers: &[Answer::json(200, "It.", schema::<first::Summary>)],
});

static SECOND_SUMMARY: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/counts",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.doc(Doc {
    operation_id: "get_counts",
    summary: "Another type of the same name.",
    request: None,
    answers: &[Answer::json(200, "It.", schema::<second::Summary>)],
});

#[test]
fn two_types_of_one_schema_name_are_refused() -> Result<(), String> {
    // Review df6428c, finding 3: the second would be dropped and its `$ref` would point at the first.
    let table =
        RouteTable::new(vec![&FIRST_SUMMARY, &SECOND_SUMMARY]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("/counts") && t.contains("schema name `Summary`")),
        "{texts:?}"
    );
    // The same type again is no clash: `test_document` writes `VersionInfo` from three entries.
    test_document()?;
    Ok(())
}

#[test]
fn an_internal_entry_is_never_in_the_public_document() -> Result<(), String> {
    let table = RouteTable::new(frame_entries()).map_err(|p| format!("{p:?}"))?;
    let public = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let internal = document(&table, Surface::Internal).map_err(|p| format!("{p:?}"))?;
    assert!(
        public["paths"]
            .as_object()
            .is_some_and(|p| p.keys().all(|k| k.starts_with("/api/v1/")))
    );
    assert!(
        internal["paths"]
            .as_object()
            .is_some_and(|p| p.keys().all(|k| k.starts_with("/internal/")))
    );
    Ok(())
}

#[test]
fn a_query_the_operations_read_is_in_the_document() -> Result<(), String> {
    // Fable review of f6792846b, finding 3: `wait_seconds` is reachable only if the document has it.
    let table = RouteTable::new(frame_entries()).map_err(|p| format!("{p:?}"))?;
    let public = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    for path in [
        "/api/v1/w/{ws}/operations/{op}",
        "/api/v1/org/operations/{op}",
    ] {
        let parameters = public["paths"][path]["get"]["parameters"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let wait = parameters
            .iter()
            .find(|p| p["name"] == "wait_seconds")
            .ok_or_else(|| format!("{path}: no wait_seconds"))?;
        assert_eq!(wait["in"], "query");
        assert_eq!(wait["schema"]["maximum"], 30);
        assert_eq!(wait["schema"]["default"], 0);
    }
    Ok(())
}

static UPLOAD: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/files/{file}",
    Credential::Public,
    Audit::Action("file.write"),
)
.bytes_body("application/x-tar")
.doc(Doc {
    operation_id: "put_file",
    summary: "Takes a file.",
    request: None,
    answers: &[Answer::empty(204, "Stored.")],
});

static DOWNLOAD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/files/{file}",
    Credential::Public,
    Audit::AuditedRead("file.download"),
)
.doc(Doc {
    operation_id: "get_file",
    summary: "Answers a file.",
    request: None,
    answers: &[Answer::bytes(200, "The file.", "application/x-tar")],
});

#[test]
fn an_answer_of_bytes_has_its_media_type() -> Result<(), String> {
    let table = RouteTable::new(vec![&DOWNLOAD]).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    assert_eq!(
        doc["paths"]["/api/v1/w/{ws}/files/{file}"]["get"]["responses"]["200"]["content"],
        serde_json::json!({"application/x-tar": {"schema": {"type": "string", "format": "binary"}}})
    );
    Ok(())
}

static BOTH_BODIES: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/files/{file}",
    Credential::Public,
    Audit::Action("file.write"),
)
.bytes_body("application/x-tar")
.doc(Doc {
    operation_id: "put_file",
    summary: "Says two kinds of body.",
    request: Some(schema::<VersionInfo>),
    answers: &[Answer::empty(204, "Stored.")],
});

#[test]
fn a_body_of_bytes_has_its_media_type() -> Result<(), String> {
    let table = RouteTable::new(vec![&UPLOAD]).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    assert_eq!(
        doc["paths"]["/api/v1/w/{ws}/files/{file}"]["put"]["requestBody"],
        serde_json::json!({
            "required": true,
            "content": {"application/x-tar": {"schema": {"type": "string", "format": "binary"}}},
        })
    );
    let table = RouteTable::new(vec![&BOTH_BODIES]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    let texts: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert_eq!(
        texts,
        ["PUT /api/v1/w/{ws}/files/{file}: a body is bytes or has a request schema, not both"]
    );
    Ok(())
}

static FORM: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/exchange",
    Credential::Public,
    Audit::Action("token.issue"),
)
.form_body()
.errors(OwnErrors {
    write: |_, _| axum::http::StatusCode::BAD_REQUEST.into_response(),
    schema: schema::<Vec<String>>,
})
.doc(Doc {
    operation_id: "exchange",
    summary: "Takes a form.",
    request: Some(schema::<VersionInfo>),
    answers: &[Answer::empty(204, "Done.")],
});

static EMPTY_FORM: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/auth/exchange",
    Credential::Public,
    Audit::Action("token.issue"),
)
.form_body()
.doc(Doc {
    operation_id: "exchange",
    summary: "Takes a form of nothing.",
    request: None,
    answers: &[Answer::empty(204, "Done.")],
});

#[test]
fn a_form_route_has_its_media_type_and_its_own_error_body() -> Result<(), String> {
    let table = RouteTable::new(vec![&FORM]).map_err(|p| format!("{p:?}"))?;
    let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
    let operation = &doc["paths"]["/api/v1/auth/exchange"]["post"];
    let body = operation["requestBody"]["content"].as_object();
    let types: Vec<&String> = body.into_iter().flat_map(serde_json::Map::keys).collect();
    assert_eq!(types, ["application/x-www-form-urlencoded"]);
    let error = operation["responses"]["default"]["content"]["application/json"]["schema"]["$ref"]
        .as_str()
        .and_then(|r| r.strip_prefix('#'))
        .and_then(|r| doc.pointer(r));
    assert_eq!(error.map(|e| &e["type"]), Some(&"array".into()));
    let table = RouteTable::new(vec![&EMPTY_FORM]).map_err(|p| format!("{p:?}"))?;
    let problems = document(&table, Surface::Public).err().unwrap_or_default();
    assert_eq!(problems.len(), 1, "{problems:?}");
    Ok(())
}
