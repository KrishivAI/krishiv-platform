// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `condition` grammar against `cel` as the reference: it is meant to be a strict subset of CEL, so every
//! expression it gives a result for has the same result in CEL. Where it gives an error, CEL may differ.

#![expect(clippy::unwrap_used, reason = "tests")]

use std::collections::HashMap;

use cel::{Context, Program, Value as Cel};
use krishiv_platform_jobs::condition::{Expression, Scope};
use proptest::prelude::*;
use serde_json::{Value, json};

struct Run {
    params: HashMap<&'static str, &'static str>,
    values: HashMap<&'static str, Value>,
}

impl Run {
    fn new() -> Self {
        Self {
            params: HashMap::from([
                ("region", "eu"),
                ("empty", ""),
                ("accent", "né"),
                ("n", "12"),
            ]),
            values: HashMap::from([
                ("rows", json!(12)),
                ("below", json!(-3)),
                ("ratio", json!(0.5)),
                ("ok", json!(true)),
                ("name", json!("eu")),
                ("tags", json!(["a", "b"])),
                ("none", Value::Null),
                ("object", json!({"a": 1})),
            ]),
        }
    }

    /// The same run as CEL variables. Integers are CEL `int`, never `uint`.
    fn context(&self) -> Context<'static, 'static> {
        let params: HashMap<String, Cel> = self
            .params
            .iter()
            .map(|(k, v)| (String::from(*k), Cel::from(*v)))
            .collect();
        let values: HashMap<String, Cel> = self
            .values
            .iter()
            .map(|(k, v)| (String::from(*k), cel_value(v)))
            .collect();
        let load: HashMap<String, Cel> = HashMap::from([
            (String::from("state"), Cel::from("succeeded")),
            (String::from("values"), Cel::from(values)),
        ]);
        let tasks = HashMap::from([(String::from("load"), Cel::from(load))]);
        let mut context = Context::default();
        context.add_variable_from_value("params", Cel::from(params));
        context.add_variable_from_value("tasks", Cel::from(tasks));
        context
    }
}

impl Scope for Run {
    fn parameter(&self, name: &str) -> Option<&str> {
        self.params.get(name).copied()
    }

    fn state(&self, task: &str) -> Option<&str> {
        (task == "load").then_some("succeeded")
    }

    fn value(&self, task: &str, name: &str) -> Option<&Value> {
        (task == "load").then(|| self.values.get(name)).flatten()
    }
}

fn cel_value(value: &Value) -> Cel {
    match value {
        Value::Null => Cel::Null,
        Value::Bool(b) => Cel::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Cel::Float(n.as_f64().unwrap()), Cel::Int),
        Value::String(s) => Cel::from(s.as_str()),
        Value::Array(a) => Cel::from(a.iter().map(cel_value).collect::<Vec<_>>()),
        Value::Object(o) => Cel::from(
            o.iter()
                .map(|(k, v)| (k.clone(), cel_value(v)))
                .collect::<HashMap<String, Cel>>(),
        ),
    }
}

/// Fails when `text` has a result here and CEL does not give the same one.
fn agrees(text: &str) -> Result<(), String> {
    let run = Run::new();
    let Ok(expression) = Expression::parse(text) else {
        return Err(format!("{text:?} does not parse"));
    };
    let Ok(ours) = expression.evaluate(&run) else {
        return Ok(());
    };
    let program = Program::compile(text).map_err(|e| format!("{text:?}: CEL refuses it: {e}"))?;
    match program.execute(&run.context()) {
        Ok(Cel::Bool(theirs)) if theirs == ours => Ok(()),
        theirs => Err(format!("{text:?}: {ours} here, {theirs:?} in CEL")),
    }
}

#[test]
fn examples_have_the_result_cel_gives() {
    let run = Run::new();
    for text in [
        "params.region == 'eu'",
        "tasks.load.values.rows > 10 && tasks.load.values.rows <= 12",
        "tasks.load.values.below < -2",
        "tasks.load.values.ratio < 1.0",
        "tasks.load.state == \"succeeded\"",
        "size(tasks.load.values.tags) == 2",
        "size(params.accent) == 2",
        "params.region in ['us', 'eu']",
        "params.region in []",
        "tasks.load.values.none == null",
        "tasks.load.values.rows != null",
        "!(params.region != 'eu') || false",
        "!!tasks.load.values.ok",
        "params.missing == 'x' && false",
        "false && params.missing == 'x'",
        "params.missing == 'x' || true",
        "true || params.missing == 'x'",
        "'a\\tb\\n' == \"a\\tb\\n\"",
        "'B' < 'a'",
        "'\u{ffff}' < '\u{10000}'",
        "9223372036854775807 > -9223372036854775807",
        // Forms the generator below does not write.
        "1 && false",
        "null || true",
        "'a' in [null, 'a']",
        "true in [true]",
        "null in [null]",
        "1.5 in [1.5]",
        "tasks.load.values.ok in [true]",
        "tasks.load.values.object == null",
        "tasks.load.values.object in [null]",
        "007 == 7",
        "00.5 < 1.0",
        "-0.05 < 0.0",
        "true\t&&\r\ntrue",
        "size('né') == 2",
        "size(tasks.load.state) == 9",
    ] {
        // Every example has a result here, so that none passes by being an error.
        assert!(
            Expression::parse(text).unwrap().evaluate(&run).is_ok(),
            "{text}"
        );
        assert_eq!(agrees(text), Ok(()));
    }
}

fn integer() -> BoxedStrategy<String> {
    prop_oneof![
        (-20_i64..20).prop_map(|i| i.to_string()),
        Just(String::from("tasks.load.values.rows")),
        Just(String::from("tasks.load.values.below")),
        Just(String::from("size(tasks.load.values.tags)")),
        Just(String::from("size(params.accent)")),
    ]
    .boxed()
}

fn decimal() -> BoxedStrategy<String> {
    prop_oneof![
        (-20_i32..20, 0_u32..100).prop_map(|(a, b)| format!("{a}.{b:02}")),
        Just(String::from("tasks.load.values.ratio")),
    ]
    .boxed()
}

fn string() -> BoxedStrategy<String> {
    prop_oneof![
        "[a-zA-Z é]{0,3}".prop_map(|s| format!("'{s}'")),
        Just(String::from("\"eu\"")),
        Just(String::from("params.region")),
        Just(String::from("params.empty")),
        Just(String::from("params.n")),
        Just(String::from("params.missing")),
        Just(String::from("tasks.load.state")),
        Just(String::from("tasks.load.values.name")),
    ]
    .boxed()
}

/// Any operand, so that two types also meet.
fn any_operand() -> BoxedStrategy<String> {
    prop_oneof![
        integer(),
        decimal(),
        string(),
        Just(String::from("null")),
        Just(String::from("true")),
        Just(String::from("tasks.load.values.none")),
        Just(String::from("tasks.load.values.tags")),
    ]
    .boxed()
}

fn comparison() -> BoxedStrategy<String> {
    let operator = || prop::sample::select(vec!["==", "!=", "<", "<=", ">", ">="]);
    let same = |operand: fn() -> BoxedStrategy<String>| {
        (operand(), operator(), operand()).prop_map(|(a, op, b)| format!("{a} {op} {b}"))
    };
    let within = |operand: fn() -> BoxedStrategy<String>| {
        (operand(), prop::collection::vec(operand(), 0..3)).prop_map(|(a, list)| {
            // A list holds literals only.
            let list: Vec<_> = list
                .into_iter()
                .filter(|v| !v.starts_with(['t', 'p', 's']))
                .collect();
            format!("{a} in [{}]", list.join(", "))
        })
    };
    prop_oneof![
        same(integer),
        same(decimal),
        same(string),
        same(any_operand),
        within(integer),
        within(string),
        Just(String::from("true")),
        Just(String::from("false")),
        Just(String::from("tasks.load.values.ok")),
    ]
    .boxed()
}

fn expression() -> impl Strategy<Value = String> {
    comparison().prop_recursive(4, 24, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} && {b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} || {b}")),
            inner.clone().prop_map(|a| format!("!({a})")),
            inner.clone().prop_map(|a| format!("({a})")),
            (inner.clone(), inner).prop_map(|(a, b)| format!("({a}) == ({b})")),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn a_result_here_is_the_result_in_cel(text in expression()) {
        prop_assert_eq!(agrees(&text), Ok(()));
    }
}
