// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The saved query document's validation and its JSON form.

use krishiv_platform_dashboards::document::{DOCUMENT_VERSION, DocumentError};
use krishiv_platform_dashboards::saved_query::{
    MAX_PARAMETERS, MAX_SQL_BYTES, Parameter, ParameterType, SavedQuery,
};

fn param(name: &str, kind: ParameterType, default: Option<&str>) -> Parameter {
    Parameter {
        name: name.to_owned(),
        kind,
        default: default.map(str::to_owned),
    }
}

fn query() -> SavedQuery {
    SavedQuery {
        version: DOCUMENT_VERSION,
        title: "Orders by region".to_owned(),
        description: String::new(),
        sql: "SELECT region, count(*) AS n FROM orders WHERE day >= :since GROUP BY region"
            .to_owned(),
        compute: None,
        parameters: vec![param("since", ParameterType::Date, Some("2026-01-01"))],
    }
}

#[test]
fn a_plain_query_is_valid() {
    assert_eq!(query().validate(), Ok(()));
}

#[test]
fn version_title_and_statement_are_checked() {
    let mut q = query();
    q.version = 2;
    assert_eq!(q.validate(), Err(DocumentError::Version(2)));
    let mut q = query();
    q.title = "  ".to_owned();
    assert_eq!(q.validate(), Err(DocumentError::NoTitle));
    let mut q = query();
    q.sql = "\n".to_owned();
    assert_eq!(q.validate(), Err(DocumentError::Sql));
    q.sql = "x".repeat(MAX_SQL_BYTES + 1);
    assert_eq!(q.validate(), Err(DocumentError::Sql));
}

#[test]
fn parameter_names_are_checked_and_unique() {
    let mut q = query();
    q.parameters
        .push(param("Since", ParameterType::String, None));
    assert_eq!(q.validate(), Err(DocumentError::Name("Since".to_owned())));
    let mut q = query();
    q.parameters
        .push(param("since", ParameterType::String, None));
    assert_eq!(
        q.validate(),
        Err(DocumentError::Duplicate("since".to_owned()))
    );
    let mut q = query();
    q.parameters = (0..=MAX_PARAMETERS)
        .map(|i| param(&format!("p{i}"), ParameterType::Long, None))
        .collect();
    assert_eq!(q.validate(), Err(DocumentError::TooMany));
}

#[test]
fn a_default_must_be_a_value_of_its_type() {
    let cases = [
        (ParameterType::String, "anything at all", true),
        (ParameterType::Long, "-42", true),
        (ParameterType::Long, "4.2", false),
        (ParameterType::Double, "4.2e3", true),
        (ParameterType::Double, "NaN", false),
        (ParameterType::Double, "inf", false),
        (ParameterType::Boolean, "true", true),
        (ParameterType::Boolean, "TRUE", false),
        (ParameterType::Date, "2026-12-31", true),
        (ParameterType::Date, "2026-13-01", false),
        (ParameterType::Date, "2026-12-00", false),
        (ParameterType::Date, "26-12-31", false),
        (ParameterType::Date, "2026-1é-31", false),
        (ParameterType::Timestamp, "2026-12-31T10:00:00Z", true),
        (ParameterType::Timestamp, "2026-12-31 10:00:00+01:00", true),
        (ParameterType::Timestamp, "2026-12-31T10:00:00", false),
        (ParameterType::Timestamp, "2026-12-31", false),
        (ParameterType::Timestamp, "2026-12-31X10:00:00Z", false),
        (ParameterType::Timestamp, "2026-12-3é10:00:00Z", false),
        // Days against the month, leap years included.
        (ParameterType::Date, "2026-02-31", false),
        (ParameterType::Date, "2026-04-31", false),
        (ParameterType::Date, "2026-02-29", false),
        (ParameterType::Date, "2028-02-29", true),
        (ParameterType::Date, "2000-02-29", true),
        (ParameterType::Date, "2100-02-29", false),
        // Everything after the date is parsed.
        (ParameterType::Timestamp, "2026-01-01TZ", false),
        (ParameterType::Timestamp, "2026-01-01T-", false),
        (ParameterType::Timestamp, "2026-01-01 garbage+", false),
        (ParameterType::Timestamp, "2026-01-01T24:00:00Z", false),
        (ParameterType::Timestamp, "2026-01-01T10:60Z", false),
        (ParameterType::Timestamp, "2026-01-01T10:00:61Z", false),
        (ParameterType::Timestamp, "2026-01-01T10:00:00.Z", false),
        (
            ParameterType::Timestamp,
            "2026-01-01T10:00:00.1234567890Z",
            false,
        ),
        (ParameterType::Timestamp, "2026-01-01T10:00:00+0100", false),
        (
            ParameterType::Timestamp,
            "2026-01-01T10:00:00+01:00x",
            false,
        ),
        (ParameterType::Timestamp, "2026-02-30T10:00:00Z", false),
        (ParameterType::Timestamp, "2026-01-01T10:00Z", true),
        (
            ParameterType::Timestamp,
            "2026-01-01T10:00:00.123456Z",
            true,
        ),
        (ParameterType::Timestamp, "2026-01-01T23:59:59-05:30", true),
    ];
    for (kind, text, ok) in cases {
        assert_eq!(kind.accepts(text), ok, "{kind:?} {text}");
        let mut q = query();
        q.parameters = vec![param("p", kind, Some(text))];
        let want = if ok {
            Ok(())
        } else {
            Err(DocumentError::Default("p".to_owned()))
        };
        assert_eq!(q.validate(), want, "{kind:?} {text}");
    }
}

#[test]
fn the_json_form_is_stable_and_strict() -> Result<(), serde_json::Error> {
    let json = serde_json::to_value(query())?;
    assert_eq!(
        json,
        serde_json::json!({
            "version": 1,
            "title": "Orders by region",
            "sql": "SELECT region, count(*) AS n FROM orders WHERE day >= :since GROUP BY region",
            "parameters": [{"name": "since", "type": "date", "default": "2026-01-01"}],
        })
    );
    let back: SavedQuery = serde_json::from_value(json)?;
    assert_eq!(back, query());
    let unknown =
        serde_json::json!({"version": 1, "title": "t", "sql": "SELECT 1", "colour": "red"});
    assert!(serde_json::from_value::<SavedQuery>(unknown).is_err());
    Ok(())
}
