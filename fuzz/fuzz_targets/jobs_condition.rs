// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The expression of a condition task, as a saved job definition carries it: parsed, then evaluated.
#![no_main]

use krishiv_platform_jobs::condition::{Expression, Scope};
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

/// Every name is bound, to the text and the value the input starts with.
struct Bound<'a> {
    text: &'a str,
    value: Value,
}

impl Scope for Bound<'_> {
    fn parameter(&self, _: &str) -> Option<&str> {
        Some(self.text)
    }

    fn state(&self, _: &str) -> Option<&str> {
        Some(self.text)
    }

    fn value(&self, _: &str, _: &str) -> Option<&Value> {
        Some(&self.value)
    }
}

// The first line is what the names are bound to, the rest the expression.
fuzz_target!(|input: &str| {
    let (text, expression) = input.split_once('\n').unwrap_or(("", input));
    if let Ok(expression) = Expression::parse(expression) {
        let value = serde_json::from_str(text).unwrap_or_else(|_| Value::from(text));
        let _ = expression.references();
        let _ = expression.evaluate(&Bound { text, value });
    }
});
