// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `metadata.krishiv`: the compute, the environment and the parameters.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use krishiv_notebook_format::{
    Document, FormatError, KrishivMetadata, ParameterType, ParameterValue,
};
use serde_json::{Value, json};

fn krishiv(metadata: &Value) -> Result<KrishivMetadata, FormatError> {
    let file =
        json!({"nbformat": 4, "nbformat_minor": 5, "cells": [], "metadata": {"krishiv": metadata}});
    let document = Document::read(&serde_json::to_vec(&file).unwrap()).unwrap();
    // A mistake in a parameter never closes the notebook.
    assert!(document.to_saved().is_ok());
    document.krishiv()
}

fn one(parameter: &Value) -> Result<KrishivMetadata, FormatError> {
    krishiv(&json!({"parameters": [parameter]}))
}

#[test]
fn every_field_is_read() {
    let read = krishiv(&json!({
        "compute": "cmp_1", "environment": "env/uv.lock", "format_version": 1,
        "parameters": [
            {"name": "region", "type": "string", "default": ["eu"], "choices": ["eu", "us"], "multi": true},
            {"name": "_n9", "type": "int", "default": "9223372036854775807"},
        ],
    }))
    .unwrap();
    assert_eq!(
        (read.compute.as_deref(), read.environment.as_deref()),
        (Some("cmp_1"), Some("env/uv.lock"))
    );
    let [region, n] = read.parameters.as_slice() else {
        panic!("two parameters")
    };
    assert!(region.multi && region.choices.len() == 2);
    assert_eq!(region.default, [ParameterValue::String("eu".into())]);
    assert_eq!((n.kind, n.multi), (ParameterType::Int, false));
    assert_eq!(n.default, [ParameterValue::Int(i64::MAX)]);
    assert_eq!(krishiv(&json!({})).unwrap(), KrishivMetadata::default());
}

#[test]
fn a_value_has_its_parameters_type() {
    let exact = 1_i64 << 53;
    for (kind, good, bad) in [
        (
            "string",
            vec![json!(""), json!("x")],
            vec![json!(1), json!(null)],
        ),
        (
            "int",
            vec![
                json!(-3),
                json!(exact),
                json!(-exact),
                json!("9007199254740993"),
                json!("-1"),
            ],
            vec![
                json!(exact + 1),
                json!(1.5),
                json!("1.5"),
                json!("+1"),
                json!(""),
                json!("9223372036854775808"),
            ],
        ),
        (
            "double",
            vec![json!(1), json!(-1.5e300)],
            vec![json!("1"), json!(true)],
        ),
        ("bool", vec![json!(true)], vec![json!("true"), json!(1)]),
        (
            "date",
            vec![json!("2026-02-28")],
            vec![
                json!("2026-02-30"),
                json!("2026-2-1"),
                json!("2026-02-28T00:00:00"),
                json!("2026-02-28Z"),
            ],
        ),
        (
            "timestamp",
            vec![
                json!("2026-01-01T00:00:00Z"),
                json!("2026-01-01T00:00:00.123456+05:30"),
            ],
            vec![
                json!("2026-01-01T00:00:00"),
                json!("2026-01-01"),
                json!("2026-01-01T00:00:00+01:00[Europe/Paris]"),
            ],
        ),
    ] {
        for default in good {
            let read = one(&json!({"name": "p", "type": kind, "default": default}));
            assert!(read.is_ok(), "{kind} {default}: {read:?}");
        }
        for default in bad {
            let read = one(&json!({"name": "p", "type": kind, "default": default}));
            assert!(read.is_err(), "{kind} {default}");
        }
    }
}

#[test]
fn a_wrong_parameter_is_named_by_its_place() {
    let long = "x".repeat(65);
    for (parameter, says) in [
        (json!("SECRET"), ".name"),
        (
            json!({"name": "1SECRET", "type": "int", "default": 1}),
            ".name",
        ),
        (json!({"name": long, "type": "int", "default": 1}), ".name"),
        (
            json!({"name": "a", "type": "SECRET", "default": 1}),
            ".type",
        ),
        (json!({"name": "a", "type": "int"}), ".default"),
        (
            json!({"name": "a", "type": "int", "default": "SECRET"}),
            ".default",
        ),
        (
            json!({"name": "a", "type": "int", "default": [1]}),
            ".default",
        ),
        (
            json!({"name": "a", "type": "int", "default": 1, "multi": true}),
            ".default",
        ),
        (
            json!({"name": "a", "type": "int", "default": 1, "multi": "SECRET"}),
            ".multi",
        ),
        (
            json!({"name": "a", "type": "int", "default": 1, "choices": []}),
            ".choices",
        ),
        (
            json!({"name": "a", "type": "int", "default": 1, "choices": ["SECRET"]}),
            ".choices",
        ),
        (
            json!({"name": "a", "type": "int", "default": 3, "choices": [1, 2]}),
            ".default",
        ),
    ] {
        let error = one(&parameter).unwrap_err();
        assert_eq!(error.class(), "KRISHIV_NOTEBOOK_INVALID");
        let text = error.to_string();
        assert!(
            text.contains(&format!("parameters[0]{says}")) && !text.contains("SECRET"),
            "{parameter}: {text}"
        );
    }
}

#[test]
fn a_name_is_used_once() {
    let p = json!({"name": "a", "type": "int", "default": 1});
    let error = krishiv(&json!({"parameters": [p, p]})).unwrap_err();
    assert!(error.to_string().contains("parameters[1].name"), "{error}");
}

#[test]
fn two_texts_of_one_instant_are_one_choice() {
    let read = one(
        &json!({"name": "t", "type": "timestamp", "default": "2026-01-01T01:00:00+01:00",
        "choices": ["2026-01-01T00:00:00Z"]}),
    );
    assert!(read.is_ok(), "{read:?}");
}
