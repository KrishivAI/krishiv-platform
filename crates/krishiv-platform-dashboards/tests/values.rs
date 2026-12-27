// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a run binds: each type's literal, the order a parameter takes its value in, and the time range.

use std::collections::BTreeMap;
use std::error::Error;

use jiff::Timestamp;
use krishiv_platform_dashboards::document::{Dashboard, DocumentError};
use krishiv_platform_dashboards::saved_query::{Parameter, ParameterType};
use krishiv_platform_dashboards::values::{ParameterProblem, TimeRange, Values};
use krishiv_platform_types::{ParamType, ParamValue as V, Parameters};
use serde_json::json;

type TestResult = Result<(), Box<dyn Error>>;

fn given(values: &[(&str, &str)]) -> BTreeMap<String, String> {
    values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn board(time_range: Option<&str>) -> Result<Dashboard, Box<dyn Error>> {
    Ok(serde_json::from_value(json!({
        "version": 1, "title": "Sales", "time_range": time_range,
        "variables": [
            {"name": "region", "label": "Region", "kind": {"type": "list", "values": ["eu", "us"]}},
            {"name": "city", "label": "City", "kind": {"type": "query", "saved_query": "cities"}},
            {"name": "least", "label": "Least", "kind": {"type": "text"}, "default": "10"},
            {"name": "search", "label": "Search", "kind": {"type": "text"}},
        ],
    }))?)
}

fn parameter(name: &str, kind: ParameterType, default: Option<&str>) -> Parameter {
    Parameter {
        name: name.to_owned(),
        kind,
        default: default.map(str::to_owned),
    }
}

#[test]
fn a_literal_binds_as_its_type() {
    for (kind, text, value) in [
        (ParameterType::String, "", Some(V::String(String::new()))),
        (ParameterType::Long, "-7", Some(V::BigInt(-7))),
        (ParameterType::Long, "7.5", None),
        (ParameterType::Double, "1e3", Some(V::Double(1000.0))),
        (ParameterType::Double, "NaN", None),
        (ParameterType::Boolean, "true", Some(V::Boolean(true))),
        (ParameterType::Boolean, "false", Some(V::Boolean(false))),
        (ParameterType::Boolean, "TRUE", None),
        (ParameterType::Date, "1970-01-02", Some(V::Date(1))),
        (ParameterType::Date, "1969-12-31", Some(V::Date(-1))),
        (ParameterType::Date, "2026-02-30", None),
        (
            ParameterType::Timestamp,
            "1970-01-01T00:00:01.5Z",
            Some(V::Timestamp(1_500_000)),
        ),
        (
            ParameterType::Timestamp,
            "1970-01-01 01:00+01:00",
            Some(V::Timestamp(0)),
        ),
        (ParameterType::Timestamp, "1970-01-01T00:00:01", None),
    ] {
        assert_eq!(kind.value(text), value, "{kind:?} {text}");
    }
}

#[test]
fn a_parameter_takes_the_variable_then_its_default() -> TestResult {
    let board = board(None)?;
    let request = given(&[("region", "us")]);
    let values =
        Values::choose(&board, &request, None, Timestamp::UNIX_EPOCH).map_err(|p| p.problem)?;
    let bound = values.typed(&[
        parameter("region", ParameterType::String, Some("eu")),
        // "All": NULL, whatever the parameter's own default is.
        parameter("city", ParameterType::String, Some("Pune")),
        parameter("least", ParameterType::Long, Some("1")),
        parameter("search", ParameterType::String, None),
        parameter("other", ParameterType::Date, Some("1970-01-03")),
    ])?;
    let text = |s: &str| V::String(s.to_owned());
    assert_eq!(
        bound,
        Parameters::Named(vec![
            ("region".to_owned(), text("us")),
            ("city".to_owned(), V::Null(ParamType::String)),
            ("least".to_owned(), V::BigInt(10)),
            ("search".to_owned(), text("")),
            ("other".to_owned(), V::Date(2)),
        ])
    );
    // A text variable left empty gives way to the parameter's default.
    let search = [parameter("search", ParameterType::Long, Some("3"))];
    assert_eq!(
        values.typed(&search)?,
        Parameters::Named(vec![("search".to_owned(), V::BigInt(3))])
    );
    // A NULL has the type of its parameter.
    let city = [parameter("city", ParameterType::Date, None)];
    assert_eq!(
        values.typed(&city)?,
        Parameters::Named(vec![("city".to_owned(), V::Null(ParamType::Date))])
    );

    let problem = |p: Parameter| values.typed(&[p]).err();
    assert_eq!(
        problem(parameter("region", ParameterType::Long, None)),
        Some(ParameterProblem::Type("region".to_owned()))
    );
    for missing in ["nobody", "time_from"] {
        assert_eq!(
            problem(parameter(missing, ParameterType::Timestamp, None)),
            Some(ParameterProblem::Missing(missing.to_owned()))
        );
    }
    // A number has no empty text.
    assert_eq!(
        problem(parameter("search", ParameterType::Long, None)),
        Some(ParameterProblem::Missing("search".to_owned()))
    );

    // A statement in the dashboard declares nothing: every variable as text.
    assert_eq!(
        values.untyped(),
        Parameters::Named(vec![
            ("city".to_owned(), V::Null(ParamType::String)),
            ("least".to_owned(), text("10")),
            ("region".to_owned(), text("us")),
            ("search".to_owned(), text("")),
        ])
    );
    Ok(())
}

#[test]
fn the_time_range_binds_two_instants() -> TestResult {
    let board = board(Some("last_24h"))?;
    let none = BTreeMap::new();
    let now: Timestamp = "1970-01-03T12:00:00Z".parse()?;
    let hour = 3_600_000_000;
    let values = Values::choose(&board, &none, None, now).map_err(|p| p.problem)?;
    let parameters = [
        parameter("time_from", ParameterType::Timestamp, None),
        parameter("time_to", ParameterType::Date, None),
    ];
    assert_eq!(
        values.typed(&parameters)?,
        Parameters::Named(vec![
            ("time_from".to_owned(), V::Timestamp(36 * hour)),
            ("time_to".to_owned(), V::Date(2)),
        ])
    );
    let as_text = [parameter("time_from", ParameterType::String, None)];
    assert_eq!(
        values.typed(&as_text),
        Err(ParameterProblem::Type("time_from".to_owned()))
    );
    // The request's range goes before the document's.
    let asked = "1970-01-01T00:00:00Z/1970-01-01T01:00:00Z";
    let values = Values::choose(&board, &none, Some(asked), now).map_err(|p| p.problem)?;
    let Parameters::Named(bound) = values.untyped() else {
        return Err("the values have names".into());
    };
    assert!(bound.ends_with(&[
        ("time_from".to_owned(), V::Timestamp(0)),
        ("time_to".to_owned(), V::Timestamp(hour)),
    ]));
    Ok(())
}

#[test]
fn a_request_that_does_not_fit_the_dashboard_is_refused() -> TestResult {
    let board = board(None)?;
    for (variables, range, field) in [
        (given(&[("nobody", "1")]), None, "variables"),
        (given(&[("region", "moon")]), None, "variables"),
        (given(&[]), Some("yesterday"), "time_range"),
    ] {
        let refused = Values::choose(&board, &variables, range, Timestamp::UNIX_EPOCH);
        assert_eq!(refused.err().map(|p| p.field), Some(field));
    }
    Ok(())
}

#[test]
fn a_stored_time_range_that_does_not_read_is_the_documents_fault() -> TestResult {
    let board = board(Some("yesterday"))?;
    let none = given(&[]);
    let field = |range| {
        Values::choose(&board, &none, range, Timestamp::UNIX_EPOCH)
            .err()
            .map(|p| p.field)
    };
    assert_eq!(field(None), Some("document"));
    assert_eq!(field(Some("soon")), Some("time_range"));
    assert_eq!(field(Some("last_24h")), None);
    Ok(())
}

#[test]
fn a_time_range_reads_or_the_document_is_refused() -> TestResult {
    for text in ["last_1m", "last_24h", "last_3660d", "last_4w"] {
        assert!(TimeRange::parse(text).is_some(), "{text}");
        assert_eq!(board(Some(text))?.validate(), Ok(()), "{text}");
    }
    for text in [
        "",
        "last_",
        "last_h",
        "last_0h",
        "last_-1h",
        "last_3661d",
        "last_99999999999999999999w",
        "last_5é",
        "last_5y",
        "1970-01-01T00:00:00Z",
        "1970-01-01T00:00:00Z/1970-01-01T00:00:00Z",
        "1970-01-02T00:00:00Z/1970-01-01T00:00:00Z",
        "1970-01-01/1970-01-02",
    ] {
        assert!(TimeRange::parse(text).is_none(), "{text}");
        assert_eq!(
            board(Some(text))?.validate(),
            Err(DocumentError::TimeRange),
            "{text}"
        );
    }
    let mut reserved = board(None)?;
    reserved.variables[2].name = "time_to".to_owned();
    assert_eq!(
        reserved.validate(),
        Err(DocumentError::Reserved("time_to".to_owned()))
    );
    Ok(())
}
