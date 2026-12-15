// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `cargo xtask openapi-compat`: the breaking-change check of `openapi.json`. It compares the generated document
//! with the **last released** one and refuses what the compatibility rules forbid and a document can show: a removed operation, parameter, field, schema or value; a new required
//! request field, parameter or body, or an optional one made required; a field of an answer made optional; a
//! changed type or format; a changed default; a removed status code; a narrower limit of a request.
//!
//! **A removal passes only as the last step of a deprecation:** the last released document had the thing `deprecated: true`
//! with an `x-krishiv-sunset` that is past today, an operation also `x-krishiv-gone: true`, and the thing was
//! deprecated in at least two released minor documents. Setting `x-krishiv-gone: true` passes only once the
//! sunset is past, and then the operation's answers may shrink to `410` and `401`. A sunset may not move earlier
//! and is at least 12 months after the thing was first deprecated (the first released document that marks it,
//! or today). A preview operation (`x-krishiv-stability: preview`) is outside the check. Anything else passes
//! only with an entry in `openapi-exceptions.toml` naming its ADR.
//!
//! The released documents are release assets: a directory of `<version>.json`, each stamped by the release with
//! `info.x-krishiv-released-at` (its date). With none, there is nothing to compare and the check passes.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Map, Value};

/// A released document.
#[derive(Debug, Clone)]
pub(crate) struct Released {
    /// `major.minor.patch`.
    pub(crate) version: (u64, u64, u64),
    /// The date it was released (`YYYY-MM-DD`), from `info.x-krishiv-released-at`.
    pub(crate) released_at: Option<String>,
    /// The document.
    pub(crate) doc: Value,
}

/// Loads `<version>.json` from `dir`, oldest first. A missing directory is no released document.
///
/// # Errors
/// A file that cannot be read or parsed, or a name that is not a release version.
pub(crate) fn load_released(dir: &Path) -> Result<Vec<Released>, Vec<String>> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        let Some(version) = parse_version(stem) else {
            errors.push(format!(
                "{}: not `<major>.<minor>.<patch>.json`",
                path.display()
            ));
            continue;
        };
        match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
        {
            Ok(doc) => out.push(Released {
                version,
                released_at: doc["info"]["x-krishiv-released-at"]
                    .as_str()
                    .map(str::to_owned),
                doc,
            }),
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    out.sort_by_key(|r| r.version);
    Ok(out)
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(|p| p.parse::<u64>().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

/// The exceptions file: each refused finding it names, with the ADR that allows it.
#[derive(Debug, Default)]
pub(crate) struct Exceptions(Vec<(String, u32)>);

impl Exceptions {
    /// Reads `openapi-exceptions.toml` (`[[exception]] finding = "..." adr = N`); a missing file is none.
    ///
    /// # Errors
    /// A file that does not parse, or an entry without a finding or an ADR number.
    pub(crate) fn load(path: &Path) -> Result<Self, Vec<String>> {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(Self::default());
        };
        let table: toml::Table =
            toml::from_str(&text).map_err(|e| vec![format!("{}: {e}", path.display())])?;
        let mut out = Vec::new();
        let entries = table.get("exception").and_then(toml::Value::as_array);
        for entry in entries.into_iter().flatten() {
            let finding = entry.get("finding").and_then(toml::Value::as_str);
            let adr = entry
                .get("adr")
                .and_then(toml::Value::as_integer)
                .and_then(|n| u32::try_from(n).ok());
            match (finding, adr) {
                (Some(f), Some(a)) => out.push((f.to_owned(), a)),
                _ => {
                    return Err(vec![format!(
                        "{}: every exception has `finding` and `adr`",
                        path.display()
                    )]);
                }
            }
        }
        Ok(Self(out))
    }

    fn allows(&self, finding: &str) -> bool {
        self.0.iter().any(|(f, _)| f == finding)
    }
}

/// Which way a schema's values travel, which decides what is a break.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dir {
    request: bool,
    answer: bool,
}

const REQUEST: Dir = Dir {
    request: true,
    answer: false,
};
const ANSWER: Dir = Dir {
    request: false,
    answer: true,
};

const METHODS: [&str; 5] = ["get", "post", "patch", "put", "delete"];

struct Check<'a> {
    released: &'a [Released],
    base: &'a Value,
    current: &'a Value,
    today: &'a str,
    findings: Vec<String>,
}

/// Every refused change of `current` against the last of `released` that `exceptions` does not allow.
#[must_use]
pub(crate) fn check(
    released: &[Released],
    current: &Value,
    today: &str,
    exceptions: &Exceptions,
) -> Vec<String> {
    let Some(last) = released.last() else {
        return Vec::new();
    };
    let mut c = Check {
        released,
        base: &last.doc,
        current,
        today,
        findings: Vec::new(),
    };
    c.operations();
    c.components();
    c.findings.retain(|f| !exceptions.allows(f));
    c.findings
}

impl Check<'_> {
    fn refuse(&mut self, at: &str, what: &str) {
        self.findings.push(format!("{at}: {what}"));
    }

    fn operations(&mut self) {
        let base_paths = self.base["paths"].as_object().cloned().unwrap_or_default();
        for (path, base_item) in &base_paths {
            for method in METHODS {
                let Some(b) = base_item.get(method) else {
                    continue;
                };
                if b["x-krishiv-stability"] == "preview" {
                    continue;
                }
                let at = format!("{} {path}", method.to_ascii_uppercase());
                let pointer = format!("/paths/{}/{method}", escape(path));
                match self.current.pointer(&pointer) {
                    None => {
                        if !self.retired(&pointer, b, true) {
                            self.refuse(&at, "operation removed");
                        }
                    }
                    Some(c) => {
                        let c = c.clone();
                        self.operation(&at, &pointer, b, &c);
                    }
                }
            }
        }
    }

    fn operation(&mut self, at: &str, pointer: &str, b: &Value, c: &Value) {
        self.sunset(at, pointer, b, c);
        let gone_now = c["x-krishiv-gone"] == true && b["x-krishiv-gone"] != true;
        if gone_now && !self.past(c) {
            self.refuse(at, "x-krishiv-gone set before the sunset has passed");
        }
        // Parameters, by where and name.
        let params =
            |op: &Value| -> Vec<Value> { op["parameters"].as_array().cloned().unwrap_or_default() };
        let (bp, cp) = (params(b), params(c));
        let find = |list: &[Value], p: &Value| {
            list.iter()
                .find(|q| q["in"] == p["in"] && q["name"] == p["name"])
                .cloned()
        };
        for p in &bp {
            let name = format!(
                "{at} parameter {} {}",
                p["in"].as_str().unwrap_or("?"),
                p["name"].as_str().unwrap_or("?")
            );
            match find(&cp, p) {
                None => {
                    if !self.retired_param(pointer, p) {
                        self.refuse(&name, "parameter removed");
                    }
                }
                Some(q) => {
                    if q["required"] == true && p["required"] != true {
                        self.refuse(&name, "optional parameter made required");
                    }
                    self.sunset_node(&name, p, &q, None);
                    self.schema(&name, &p["schema"], &q["schema"], REQUEST);
                }
            }
        }
        for q in &cp {
            if q["required"] == true && find(&bp, q).is_none() {
                let name = format!(
                    "{at} parameter {} {}",
                    q["in"].as_str().unwrap_or("?"),
                    q["name"].as_str().unwrap_or("?")
                );
                self.refuse(&name, "new required parameter");
            }
        }
        // The request body.
        let body = |op: &Value| op["requestBody"]["content"]["application/json"]["schema"].clone();
        match (b.get("requestBody"), c.get("requestBody")) {
            (None, Some(cb)) if cb["required"] == true => {
                self.refuse(at, "new required request body")
            }
            (Some(bb), Some(cb)) => {
                if cb["required"] == true && bb["required"] != true {
                    self.refuse(at, "optional request body made required");
                }
                self.schema(&format!("{at} request"), &body(b), &body(c), REQUEST);
            }
            (Some(_), None) => self.refuse(at, "request body removed"),
            _ => {}
        }
        // Answers.
        let base_answers = b["responses"].as_object().cloned().unwrap_or_default();
        if gone_now {
            let left: Vec<&String> = c["responses"]
                .as_object()
                .map(|r| r.keys().collect())
                .unwrap_or_default();
            if left
                .iter()
                .any(|k| !["410", "401", "default"].contains(&k.as_str()))
            {
                self.refuse(
                    at,
                    "an operation marked x-krishiv-gone answers only 410 and 401",
                );
            }
            return;
        }
        for (status, base_answer) in &base_answers {
            let Some(ca) = c["responses"].get(status) else {
                self.refuse(at, &format!("answer {status} removed"));
                continue;
            };
            let schema = |a: &Value| a["content"]["application/json"]["schema"].clone();
            self.schema(
                &format!("{at} answer {status}"),
                &schema(base_answer),
                &schema(ca),
                ANSWER,
            );
        }
    }

    fn components(&mut self) {
        let base = self.base["components"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let current = self.current["components"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (name, b) in &base {
            let at = format!("schema {name}");
            let dir = usage(self.base, name);
            match current.get(name) {
                None => {
                    if !self.schema_retired(name) {
                        self.refuse(&at, "schema removed");
                    }
                }
                Some(c) => self.schema_at(
                    &at,
                    &format!("/components/schemas/{}", escape(name)),
                    b,
                    c,
                    dir,
                ),
            }
        }
    }

    fn schema(&mut self, at: &str, b: &Value, c: &Value, dir: Dir) {
        self.schema_at(at, "", b, c, dir);
    }

    /// Compares one schema; `pointer` locates it in the documents when it is a component's (for deprecation
    /// history of its fields), empty otherwise.
    fn schema_at(&mut self, at: &str, pointer: &str, b: &Value, c: &Value, dir: Dir) {
        if b.is_null() {
            return;
        }
        if c.is_null() {
            self.refuse(at, "schema removed");
            return;
        }
        if b.get("$ref") != c.get("$ref") {
            self.refuse(at, "type changed");
            return;
        }
        if b.get("$ref").is_some() {
            return;
        }
        if norm_type(b) != norm_type(c) || b.get("format") != c.get("format") {
            self.refuse(at, "type changed");
            return;
        }
        if b.get("default") != c.get("default") {
            self.refuse(at, "default changed");
        }
        if let Some(values) = b["enum"].as_array() {
            let now: Vec<&Value> = c["enum"]
                .as_array()
                .map(|v| v.iter().collect())
                .unwrap_or_default();
            for v in values {
                if !now.contains(&v) {
                    self.refuse(at, &format!("value {v} removed"));
                }
            }
        }
        if dir.request {
            self.limits(at, b, c);
        }
        // Fields.
        let names = |s: &Value| -> BTreeSet<String> {
            s["required"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (breq, creq) = (names(b), names(c));
        let empty = Map::new();
        let bprops = b["properties"].as_object().unwrap_or(&empty);
        let cprops = c["properties"].as_object().unwrap_or(&empty);
        for (field, bf) in bprops {
            let fat = format!("{at}.{field}");
            let fpointer =
                (!pointer.is_empty()).then(|| format!("{pointer}/properties/{}", escape(field)));
            match cprops.get(field) {
                None => {
                    let retired = fpointer
                        .as_deref()
                        .is_some_and(|p| self.retired(p, bf, false));
                    if !retired {
                        self.refuse(&fat, "field removed");
                    }
                }
                Some(cf) => {
                    if let Some(p) = &fpointer {
                        self.sunset_node(&fat, bf, cf, Some(p));
                    }
                    self.schema_at(&fat, fpointer.as_deref().unwrap_or(""), bf, cf, dir);
                }
            }
        }
        if dir.request {
            for field in creq.difference(&breq) {
                self.refuse(&format!("{at}.{field}"), "request field made required");
            }
        }
        if dir.answer {
            for field in breq.difference(&creq) {
                if cprops.contains_key(field) {
                    self.refuse(&format!("{at}.{field}"), "answer field made optional");
                }
            }
        }
        if b.get("items").is_some() {
            self.schema(&format!("{at}[]"), &b["items"], &c["items"], dir);
        }
        for key in ["oneOf", "anyOf", "allOf"] {
            let Some(bv) = b[key].as_array() else {
                continue;
            };
            let cv = c[key].as_array().cloned().unwrap_or_default();
            if cv.len() < bv.len() {
                self.refuse(at, &format!("{key} variant removed"));
            }
            for (i, (bi, ci)) in bv.iter().zip(cv.iter()).enumerate() {
                self.schema(&format!("{at}.{key}[{i}]"), bi, ci, dir);
            }
        }
    }

    fn limits(&mut self, at: &str, b: &Value, c: &Value) {
        let num = |v: &Value, k: &str| v.get(k).and_then(Value::as_f64);
        for k in [
            "maxLength",
            "maxItems",
            "maximum",
            "exclusiveMaximum",
            "maxProperties",
        ] {
            if let Some(cv) = num(c, k)
                && num(b, k).is_none_or(|bv| cv < bv)
            {
                self.refuse(at, &format!("{k} narrowed"));
            }
        }
        for k in [
            "minLength",
            "minItems",
            "minimum",
            "exclusiveMinimum",
            "minProperties",
        ] {
            if let Some(cv) = num(c, k)
                && num(b, k).is_none_or(|bv| cv > bv)
            {
                self.refuse(at, &format!("{k} narrowed"));
            }
        }
        if c.get("pattern").is_some() && b.get("pattern") != c.get("pattern") {
            self.refuse(at, "pattern changed");
        }
    }

    /// Whether a removed component left with its operations (the deprecation rule): no operation of the
    /// current document refers to it, and every operation of the last released document that did is retired
    /// (removed at the last step of a deprecation) or is gone in the current one (`x-krishiv-gone`, whose old answers left
    /// the document with it).
    fn schema_retired(&self, name: &str) -> bool {
        let target = format!("#/components/schemas/{name}");
        let operations = |doc: &'_ Value| -> Vec<(String, Value)> {
            let mut found = Vec::new();
            for (path, item) in doc["paths"].as_object().into_iter().flat_map(Map::iter) {
                for method in METHODS {
                    if let Some(op) = item.get(method) {
                        found.push((format!("/paths/{}/{method}", escape(path)), op.clone()));
                    }
                }
            }
            found
        };
        let uses = |doc: &Value, op: &Value| {
            ["requestBody", "parameters", "responses"]
                .iter()
                .any(|part| refers(doc, &op[*part], &target, &mut BTreeSet::new()))
        };
        if operations(self.current)
            .iter()
            .any(|(_, op)| uses(self.current, op))
        {
            return false;
        }
        operations(self.base)
            .iter()
            .filter(|(_, op)| uses(self.base, op))
            .all(|(pointer, b)| match self.current.pointer(pointer) {
                None => b["x-krishiv-stability"] == "preview" || self.retired(pointer, b, true),
                Some(c) => c["x-krishiv-gone"] == true,
            })
    }

    /// Whether the sunset of `node` (`x-krishiv-sunset`) is before today.
    fn past(&self, node: &Value) -> bool {
        node["x-krishiv-sunset"]
            .as_str()
            .is_some_and(|s| s < self.today)
    }

    /// Whether removing the thing at `pointer` (whose last released form is `b`) is the last step of a deprecation.
    fn retired(&self, pointer: &str, b: &Value, operation: bool) -> bool {
        b["deprecated"] == true
            && self.past(b)
            && (!operation || b["x-krishiv-gone"] == true)
            && self.deprecated_minors(|doc| doc.pointer(pointer).cloned()) >= 2
    }

    fn retired_param(&self, op_pointer: &str, p: &Value) -> bool {
        p["deprecated"] == true
            && self.past(p)
            && self.deprecated_minors(|doc| find_param(doc, op_pointer, p)) >= 2
    }

    /// In how many released minor versions the thing `locate` finds is `deprecated: true`.
    fn deprecated_minors(&self, locate: impl Fn(&Value) -> Option<Value>) -> usize {
        self.released
            .iter()
            .filter(|r| locate(&r.doc).is_some_and(|n| n["deprecated"] == true))
            .map(|r| (r.version.0, r.version.1))
            .collect::<BTreeSet<_>>()
            .len()
    }

    fn sunset(&mut self, at: &str, pointer: &str, b: &Value, c: &Value) {
        self.sunset_node(at, b, c, Some(pointer));
    }

    /// The sunset rules of one thing: it may not move earlier, and it is at least 12 months after the first
    /// deprecation. `history` locates the thing in the released documents (`None`: only the last is known).
    fn sunset_node(&mut self, at: &str, b: &Value, c: &Value, history: Option<&str>) {
        let Some(sunset) = c["x-krishiv-sunset"].as_str() else {
            return;
        };
        if let Some(before) = b["x-krishiv-sunset"].as_str()
            && sunset < before
        {
            self.refuse(at, &format!("sunset moved earlier ({before} to {sunset})"));
        }
        let first = history.and_then(|p| {
            self.released
                .iter()
                .find(|r| r.doc.pointer(p).is_some_and(|n| n["deprecated"] == true))
        });
        let from = match first {
            Some(r) => match &r.released_at {
                Some(d) => d.clone(),
                None => {
                    self.refuse(at, "a released document without info.x-krishiv-released-at");
                    return;
                }
            },
            None if b["deprecated"] == true => return,
            None => self.today.to_owned(),
        };
        let earliest = plus_one_year(&from);
        if sunset < earliest.as_str() {
            self.refuse(
                at,
                &format!("sunset {sunset} is less than 12 months after the deprecation ({from})"),
            );
        }
    }
}

fn find_param(doc: &Value, op_pointer: &str, p: &Value) -> Option<Value> {
    doc.pointer(op_pointer)?["parameters"]
        .as_array()?
        .iter()
        .find(|q| q["in"] == p["in"] && q["name"] == p["name"])
        .cloned()
}

/// Which way a component's values travel in `doc`: from a request, in an answer, or both (both when unused).
fn usage(doc: &Value, name: &str) -> Dir {
    let target = format!("#/components/schemas/{name}");
    let mut dir = Dir {
        request: false,
        answer: false,
    };
    let mut seen = BTreeSet::new();
    let mut walk = |root: &Value, d: Dir, dir: &mut Dir| {
        if refers(doc, root, &target, &mut seen) {
            dir.request |= d.request;
            dir.answer |= d.answer;
        }
        seen.clear();
    };
    for item in doc["paths"].as_object().into_iter().flat_map(Map::values) {
        for method in METHODS {
            let Some(op) = item.get(method) else { continue };
            walk(&op["requestBody"], REQUEST, &mut dir);
            walk(&op["parameters"], REQUEST, &mut dir);
            walk(&op["responses"], ANSWER, &mut dir);
        }
    }
    if dir.request || dir.answer {
        dir
    } else {
        Dir {
            request: true,
            answer: true,
        }
    }
}

/// Whether `value` refers to `target`, directly or through other components.
fn refers(doc: &Value, value: &Value, target: &str, seen: &mut BTreeSet<String>) -> bool {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get("$ref") {
                if r == target {
                    return true;
                }
                if seen.insert(r.clone())
                    && let Some(name) = r.strip_prefix("#/components/schemas/")
                    && refers(doc, &doc["components"]["schemas"][name], target, seen)
                {
                    return true;
                }
            }
            map.values().any(|v| refers(doc, v, target, seen))
        }
        Value::Array(items) => items.iter().any(|v| refers(doc, v, target, seen)),
        _ => false,
    }
}

fn norm_type(schema: &Value) -> Vec<String> {
    let mut types: Vec<String> = match &schema["type"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    types.sort();
    types
}

/// A JSON pointer token.
fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// `YYYY-MM-DD` one year later, as a string that compares correctly with other dates.
fn plus_one_year(date: &str) -> String {
    match date.split_once('-') {
        Some((year, rest)) => match year.parse::<u32>() {
            Ok(y) => format!("{:04}-{rest}", y + 1),
            Err(_) => date.to_owned(),
        },
        None => date.to_owned(),
    }
}

/// Today's date in UTC, `YYYY-MM-DD` (no date crate: the civil-from-days algorithm).
#[must_use]
pub(crate) fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
#[path = "openapi_compat_tests.rs"]
mod tests;
