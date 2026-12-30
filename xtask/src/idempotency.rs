// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask idempotency [--check]`: the operations the console sends an `Idempotency-Key` on, written from the
//! marks in `openapi.json`. An operation only the console's draft document has takes its mark from there; once
//! `openapi.json` serves it, `openapi.json` alone decides.
//!
//! An operation whose request body reaches `format: password` in either document is left out, whatever its mark: the
//! server keeps a fast hash of a keyed body, which must not be made of a secret (`REQUEST_NOT_HASHED` in
//! `krishiv-platform-identity`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;

const SERVED: &str = "openapi.json";
const DRAFT: &str = "ui/apps/console/api/openapi.stub.json";
const FILE: &str = "ui/apps/console/src/lib/api/idempotent.gen.ts";
const HEADER_NAME: &str = "Idempotency-Key";
/// Where every operation of the API is.
const PREFIX: &str = "/api/v1/";
pub(crate) const METHODS: &[&str] = &["delete", "get", "patch", "post", "put"];

/// Writes the list, or with `--check` fails when the committed file differs.
pub(crate) fn command(root: &Path, args: &[String]) -> Result<(), Vec<String>> {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => {
            return Err(vec![format!(
                "idempotency: unknown arguments {args:?} (usage: cargo xtask idempotency [--check])"
            )]);
        }
    };
    let failed = |file: &str, e: &dyn std::fmt::Display| vec![format!("{file}: {e}")];
    let read = |file: &str| -> Result<Value, Vec<String>> {
        let source = std::fs::read_to_string(root.join(file)).map_err(|e| failed(file, &e))?;
        serde_json::from_str(&source).map_err(|e| failed(file, &e))
    };
    let text = keyed(&read(SERVED)?, &read(DRAFT)?)
        .and_then(|operations| typescript(&operations))
        .map_err(|e| vec![e])?;
    let path = root.join(FILE);
    if check {
        if std::fs::read_to_string(&path).map_err(|e| failed(FILE, &e))? != text {
            return Err(vec![format!(
                "{FILE} is not what {SERVED} and {DRAFT} give; run `cargo xtask idempotency` and commit it"
            )]);
        }
        return Ok(());
    }
    std::fs::write(&path, text).map_err(|e| failed(FILE, &e))
}

/// What one document says of one operation.
#[derive(Clone, Copy)]
struct Operation {
    marked: bool,
    secret_body: bool,
}

/// The operations to key, as `METHOD /path`.
fn keyed(served: &Value, draft: &Value) -> Result<BTreeSet<String>, String> {
    let served = operations(served).map_err(|e| format!("{SERVED}: {e}"))?;
    let draft = operations(draft).map_err(|e| format!("{DRAFT}: {e}"))?;
    let names: BTreeSet<&String> = served.keys().chain(draft.keys()).collect();
    Ok(names
        .into_iter()
        .filter(|name| {
            let both = [served.get(*name), draft.get(*name)];
            let decides = both.into_iter().flatten().next();
            decides.is_some_and(|o| o.marked) && !both.into_iter().flatten().any(|o| o.secret_body)
        })
        .cloned()
        .collect())
}

/// Every operation of `document`, by `METHOD /path`.
fn operations(document: &Value) -> Result<BTreeMap<String, Operation>, String> {
    let paths = document
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("no paths")?;
    let mut out = BTreeMap::new();
    for (path, item) in paths {
        for method in METHODS {
            let Some(operation) = item.get(*method) else {
                continue;
            };
            let name = format!("{} {path}", method.to_uppercase());
            let mut marked = false;
            for parameter in
                parameters(document, item, operation).map_err(|e| format!("{name}: {e}"))?
            {
                marked |= is_parameter(parameter, "header", HEADER_NAME);
            }
            let secret_body = match operation.get("requestBody") {
                Some(body) => reaches_password(document, body, &mut BTreeSet::new())
                    .map_err(|e| format!("{name}: {e}"))?,
                None => false,
            };
            out.insert(
                name,
                Operation {
                    marked,
                    secret_body,
                },
            );
        }
    }
    Ok(out)
}

/// The parameters of `operation`, those of its path `item` first, with every `$ref` followed.
pub(crate) fn parameters<'a>(
    document: &'a Value,
    item: &'a Value,
    operation: &'a Value,
) -> Result<Vec<&'a Value>, String> {
    [item, operation]
        .into_iter()
        .filter_map(|owner| owner.get("parameters").and_then(Value::as_array))
        .flatten()
        .map(|parameter| resolve(document, parameter))
        .collect()
}

/// Whether `parameter` is `name` in `place` (`header`, `query`). Header names have no case.
pub(crate) fn is_parameter(parameter: &Value, place: &str, name: &str) -> bool {
    parameter.get("in").and_then(Value::as_str) == Some(place)
        && parameter
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n == name || (place == "header" && n.eq_ignore_ascii_case(name)))
}

/// The value a chain of `$ref`s ends at. A chain longer than any real one is a loop.
fn resolve<'a>(document: &'a Value, mut value: &'a Value) -> Result<&'a Value, String> {
    for _ in 0..16 {
        let Some(reference) = value.get("$ref").and_then(Value::as_str) else {
            return Ok(value);
        };
        value = target(document, reference)?;
    }
    Err("a `$ref` that leads back to itself".to_owned())
}

/// What `reference` names in `document`.
fn target<'a>(document: &'a Value, reference: &str) -> Result<&'a Value, String> {
    reference
        .strip_prefix('#')
        .and_then(|pointer| document.pointer(pointer))
        .ok_or_else(|| format!("`{reference}` names nothing in the document"))
}

/// Whether `value`, with every `$ref` in it followed once, holds `format: password`.
fn reaches_password<'a>(
    document: &'a Value,
    value: &'a Value,
    seen: &mut BTreeSet<&'a str>,
) -> Result<bool, String> {
    match value {
        Value::Array(items) => {
            for item in items {
                if reaches_password(document, item, seen)? {
                    return Ok(true);
                }
            }
        }
        Value::Object(map) => {
            if map.get("format").and_then(Value::as_str) == Some("password") {
                return Ok(true);
            }
            if let Some(reference) = map.get("$ref").and_then(Value::as_str)
                && seen.insert(reference)
                && reaches_password(document, target(document, reference)?, seen)?
            {
                return Ok(true);
            }
            for item in map.values() {
                if reaches_password(document, item, seen)? {
                    return Ok(true);
                }
            }
        }
        _ => {}
    }
    Ok(false)
}

/// The TypeScript module, laid out as Prettier would. Every page loads it, so it holds what the operations share once:
/// the paths are listed under their method, without the prefix they all have.
fn typescript(operations: &BTreeSet<String>) -> Result<String, String> {
    let mut methods: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for operation in operations {
        let (method, path) = operation
            .split_once(' ')
            .and_then(|(method, path)| Some((method, path.strip_prefix(PREFIX)?)))
            .ok_or_else(|| format!("`{operation}` is not a method and a path under {PREFIX}"))?;
        methods.entry(method).or_default().push(path);
    }
    let mut out = String::from(
        "// SPDX-License-Identifier: AGPL-3.0-only\n\
         // Copyright 2026 Krishiv AI\n\
         // Written by `cargo xtask idempotency` from openapi.json and api/openapi.stub.json. Do not edit.\n\n\
         // By method, the paths after `/api/v1/`, one on a line.\n\
         const PATHS = {\n",
    );
    for (method, paths) in methods {
        let _ = writeln!(out, "  {method}: `\n{}\n`,", paths.join("\n"));
    }
    out.push_str(
        "};\n\n\
         /** The operations that take an `Idempotency-Key`, less those whose request body holds a secret. */\n\
         export const IDEMPOTENT_OPERATIONS: ReadonlySet<string> = new Set(\n  \
         Object.entries(PATHS).flatMap(([method, paths]) =>\n    \
         paths\n      .trim()\n      .split(\"\\n\")\n      .map((path) => `${method} /api/v1/${path}`),\n  \
         ),\n);\n",
    );
    Ok(out)
}

#[cfg(test)]
#[path = "idempotency_tests.rs"]
mod tests;
