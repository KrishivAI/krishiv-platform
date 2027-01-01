// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `cargo xtask sdks [--check]`: the generated part of the Python SDK, `TypedDict` models and the table of
//! operations, written from `openapi.json`. The client around it is written by hand (TA1.7).
//!
//! A schema keyword this module does not know is an error, and so is a shape it cannot type, so a new construct
//! is never typed wrongly in silence. One shape is loose on purpose: an object with its own `properties` inside
//! another schema is `dict[str, Any]`, because it has no name to give a class.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use serde_json::{Map, Value};

const DOCUMENT: &str = "openapi.json";
const FILE: &str = "sdks/python/src/krishiv_platform/_generated.py";

/// Keywords that do not change the Python type.
const IGNORED: &[&str] = &[
    "description",
    "example",
    "examples",
    "format",
    "maxItems",
    "maxLength",
    "maximum",
    "minItems",
    "minLength",
    "minimum",
    "not",
    "pattern",
    "propertyNames",
    "x-krishiv-open",
];
const TYPED: &[&str] = &[
    "$ref",
    "additionalProperties",
    "allOf",
    "anyOf",
    "enum",
    "items",
    "oneOf",
    "prefixItems",
    "properties",
    "required",
    "type",
];
const METHODS: &[&str] = &["delete", "get", "patch", "post", "put"];

/// Writes the models, or with `--check` fails when the committed file differs.
pub(crate) fn command(root: &Path, args: &[String]) -> Result<(), Vec<String>> {
    let check = match args {
        [] => false,
        [a] if a == "--check" => true,
        _ => {
            return Err(vec![format!(
                "sdks: unknown arguments {args:?} (usage: cargo xtask sdks [--check])"
            )]);
        }
    };
    let failed = |file: &str, e: &dyn std::fmt::Display| vec![format!("{file}: {e}")];
    let source = std::fs::read_to_string(root.join(DOCUMENT)).map_err(|e| failed(DOCUMENT, &e))?;
    let document: Value = serde_json::from_str(&source).map_err(|e| failed(DOCUMENT, &e))?;
    let text = python(&document).map_err(|e| failed(DOCUMENT, &e))?;
    let path = root.join(FILE);
    if check {
        if std::fs::read_to_string(&path).map_err(|e| failed(FILE, &e))? != text {
            return Err(vec![format!(
                "{FILE} is not what {DOCUMENT} gives; run `cargo xtask sdks` and commit it"
            )]);
        }
    } else {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|e| failed(FILE, &e))?;
        }
        std::fs::write(&path, text).map_err(|e| failed(FILE, &e))?;
    }
    Ok(())
}

/// The Python module for `document`.
fn python(document: &Value) -> Result<String, String> {
    let schemas = document
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .ok_or("no components.schemas")?;
    let mut out = String::from(
        "# SPDX-License-Identifier: Apache-2.0\n\
         # Copyright 2026 Krishiv AI\n\
         \"\"\"Models and operations, written by `cargo xtask sdks` from openapi.json. Do not edit.\"\"\"\n\n\
         from __future__ import annotations\n\n\
         from typing import Any, Literal, NotRequired, Required, TypeAlias, TypedDict, Union\n",
    );
    // Classes first, a base before its child, then the aliases. Python evaluates both at once, so the references
    // in them are quoted.
    let mut classes: BTreeMap<String, Class> = BTreeMap::new();
    let mut aliases = String::new();
    let mut names: Vec<&String> = schemas.keys().collect();
    names.sort_unstable();
    for name in names {
        let schema = object(&schemas[name], name)?;
        if let Some(parts) = object_parts(schema, name)? {
            add_class(&mut classes, name, typed_dict(name, schema, &parts)?)?;
        } else if let Some(variants) = tagged_variants(schema, name)? {
            let mut types = Vec::new();
            for (class, variant) in variants {
                if schemas.contains_key(&class) {
                    return Err(format!(
                        "{name}: its variant `{class}` is a schema's name too"
                    ));
                }
                types.push(format!("\"{class}\""));
                let dict = typed_dict(&class, variant, &[variant])?;
                add_class(&mut classes, &class, dict)?;
            }
            let _ = write!(aliases, "\n{name}: TypeAlias = {}\n", union(types));
        } else {
            let ty = type_of(schema, name)?;
            let _ = write!(aliases, "\n{name}: TypeAlias = {ty}\n");
        }
    }
    let mut written = Vec::new();
    for name in classes.keys() {
        write_class(&mut out, name, &classes, &mut written, &mut Vec::new())?;
    }
    out.push_str(&aliases);
    out.push_str("\n\n__all__ = [\n    \"OPERATIONS\",\n");
    let exported: BTreeSet<&String> = schemas.keys().chain(classes.keys()).collect();
    for name in exported {
        let _ = writeln!(out, "    \"{name}\",");
    }
    out.push_str("]\n");
    write_operations(&mut out, document)?;
    Ok(out)
}

fn object<'a>(value: &'a Value, at: &str) -> Result<&'a Map<String, Value>, String> {
    let map = value
        .as_object()
        .ok_or_else(|| format!("{at}: not a schema object"))?;
    match map
        .keys()
        .find(|k| !IGNORED.contains(&k.as_str()) && !TYPED.contains(&k.as_str()))
    {
        Some(k) => Err(format!("{at}: unknown schema keyword `{k}`")),
        None => Ok(map),
    }
}

/// A `TypedDict`'s text and the names of its bases.
struct Class {
    text: String,
    bases: Vec<String>,
}

fn add_class(
    classes: &mut BTreeMap<String, Class>,
    name: &str,
    class: Class,
) -> Result<(), String> {
    match classes.insert(name.to_owned(), class) {
        Some(_) => Err(format!("{name}: two classes of this name")),
        None => Ok(()),
    }
}

/// The name of a class and the schema it is made from.
type NamedSchema<'a> = (String, &'a Map<String, Value>);

/// The variants of a `oneOf` told apart by a `type` of one value, each with its class name (`Viz` and `bar_chart`
/// give `VizBarChart`); `None` for any other schema.
fn tagged_variants<'a>(
    schema: &'a Map<String, Value>,
    name: &str,
) -> Result<Option<Vec<NamedSchema<'a>>>, String> {
    let Some(choices) = schema.get("oneOf").and_then(Value::as_array) else {
        return Ok(None);
    };
    let mut variants = Vec::new();
    for choice in choices {
        let tag = choice
            .pointer("/properties/type/enum")
            .and_then(Value::as_array);
        let Some([Value::String(tag)]) = tag.map(Vec::as_slice) else {
            return Ok(None);
        };
        let mut class = name.to_owned();
        for word in tag.split(|c: char| !c.is_ascii_alphanumeric()) {
            let mut letters = word.chars();
            class.extend(letters.next().map(|c| c.to_ascii_uppercase()));
            class.push_str(letters.as_str());
        }
        variants.push((class, object(choice, name)?));
    }
    Ok(Some(variants))
}

/// Writes `name` after its bases, once. `open` holds the children that asked for it.
fn write_class<'a>(
    out: &mut String,
    name: &'a str,
    classes: &'a BTreeMap<String, Class>,
    written: &mut Vec<&'a str>,
    open: &mut Vec<&'a str>,
) -> Result<(), String> {
    if written.contains(&name) {
        return Ok(());
    }
    if open.contains(&name) {
        return Err(format!("{name}: an `allOf` that includes itself"));
    }
    let class = classes
        .get(name)
        .ok_or_else(|| format!("{name}: an `allOf` base without properties"))?;
    open.push(name);
    for base in &class.bases {
        write_class(out, base, classes, written, open)?;
    }
    open.pop();
    written.push(name);
    out.push_str(&class.text);
    Ok(())
}

/// The parts of a schema that becomes a `TypedDict`: an object with properties, or an `allOf` of such objects
/// and references to them.
type Parts<'a> = Vec<&'a Map<String, Value>>;

/// `None` for any other schema.
fn object_parts<'a>(schema: &'a Map<String, Value>, at: &str) -> Result<Option<Parts<'a>>, String> {
    if schema.contains_key("properties") {
        if schema.contains_key("allOf") {
            return Err(format!("{at}: `properties` beside `allOf`"));
        }
        return Ok(Some(vec![schema]));
    }
    let Some(all) = schema.get("allOf").and_then(Value::as_array) else {
        return Ok(None);
    };
    all.iter()
        .map(|part| object(part, at))
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn typed_dict(
    name: &str,
    schema: &Map<String, Value>,
    parts: &[&Map<String, Value>],
) -> Result<Class, String> {
    let mut out = String::new();
    let mut bases = Vec::new();
    let mut fields = Vec::new();
    for part in parts {
        if let Some(reference) = part.get("$ref") {
            bases.push(reference_name(reference, name)?);
            continue;
        }
        let required: Vec<&str> = part
            .get("required")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let Some(properties) = part.get("properties").and_then(Value::as_object) else {
            return Err(format!("{name}: an `allOf` part without properties"));
        };
        for (field, property) in properties {
            let at = format!("{name}.{field}");
            let ty = type_of(object(property, &at)?, &at)?;
            let wrapper = if required.contains(&field.as_str()) {
                "Required"
            } else {
                "NotRequired"
            };
            fields.push((field.as_str(), format!("{wrapper}[{ty}]")));
        }
    }
    let base = if bases.is_empty() {
        "TypedDict".to_owned()
    } else {
        bases.join(", ")
    };
    let doc = schema.get("description").and_then(Value::as_str);
    if fields.iter().any(|(f, _)| !is_field_name(f)) {
        // A field named like a Python keyword, or with a dot in its name, has no class form.
        if !bases.is_empty() {
            return Err(format!(
                "{name}: a field without a class form in an `allOf`"
            ));
        }
        let _ = write!(out, "\n\n{name} = TypedDict(\n    \"{name}\",\n    {{\n");
        for (field, ty) in &fields {
            let _ = writeln!(out, "        \"{field}\": {},", quoted(ty));
        }
        out.push_str("    },\n)\n");
        return Ok(Class { text: out, bases });
    }
    let _ = write!(out, "\n\nclass {name}({base}):\n");
    if let Some(doc) = doc {
        let _ = writeln!(out, "    \"\"\"{}\"\"\"\n", docstring(doc));
    }
    if fields.is_empty() {
        out.push_str("    pass\n");
    }
    for (field, ty) in fields {
        let _ = writeln!(out, "    {field}: {ty}");
    }
    Ok(Class { text: out, bases })
}

fn type_of(schema: &Map<String, Value>, at: &str) -> Result<String, String> {
    if let Some(reference) = schema.get("$ref") {
        // Quoted: an alias is evaluated where it stands, before a later name exists.
        return Ok(format!("\"{}\"", reference_name(reference, at)?));
    }
    if schema.contains_key("allOf") {
        return Err(format!("{at}: an `allOf` inside a schema"));
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        let literals = values
            .iter()
            .map(|v| python_literal(v, at))
            .collect::<Result<Vec<_>, _>>()?;
        let literal = format!("Literal[{}]", literals.join(", "));
        let nullable = schema
            .get("type")
            .and_then(Value::as_array)
            .is_some_and(|t| t.iter().any(|v| v == "null"));
        return Ok(if nullable {
            union(vec![literal, "None".to_owned()])
        } else {
            literal
        });
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(choices) = schema.get(keyword).and_then(Value::as_array) {
            let types = choices
                .iter()
                .map(|c| type_of(object(c, at)?, at))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(union(types));
        }
    }
    match schema.get("type") {
        None => Ok("Any".to_owned()),
        Some(Value::String(t)) => simple(t, schema, at),
        Some(Value::Array(types)) => types
            .iter()
            .map(|t| simple(t.as_str().unwrap_or_default(), schema, at))
            .collect::<Result<Vec<_>, _>>()
            .map(union),
        Some(other) => Err(format!("{at}: `type` is {other}")),
    }
}

/// A value of an `enum` as Python writes it.
fn python_literal(value: &Value, at: &str) -> Result<String, String> {
    match value {
        Value::Null => Ok("None".to_owned()),
        Value::Bool(true) => Ok("True".to_owned()),
        Value::Bool(false) => Ok("False".to_owned()),
        Value::String(_) | Value::Number(_) => Ok(value.to_string()),
        _ => Err(format!("{at}: an `enum` value {value}")),
    }
}

fn simple(name: &str, schema: &Map<String, Value>, at: &str) -> Result<String, String> {
    Ok(match name {
        "string" => "str".to_owned(),
        "boolean" => "bool".to_owned(),
        "integer" => "int".to_owned(),
        "number" => "float".to_owned(),
        "null" => "None".to_owned(),
        "array" => match (schema.get("prefixItems"), schema.get("items")) {
            // A tuple: JSON decodes it to a list, so it is a list of any of its positions' types.
            (Some(Value::Array(prefix)), None | Some(Value::Bool(false))) => {
                let types = prefix
                    .iter()
                    .map(|p| type_of(object(p, at)?, at))
                    .collect::<Result<Vec<_>, _>>()?;
                format!("list[{}]", union(types))
            }
            (Some(_), _) => return Err(format!("{at}: `prefixItems` in a shape with no type")),
            (None, Some(items)) => format!("list[{}]", type_of(object(items, at)?, at)?),
            (None, None) => "list[Any]".to_owned(),
        },
        "object" => match schema.get("additionalProperties") {
            Some(values @ Value::Object(map)) if !map.is_empty() => {
                format!("dict[str, {}]", type_of(object(values, at)?, at)?)
            }
            _ => "dict[str, Any]".to_owned(),
        },
        other => return Err(format!("{at}: unknown type `{other}`")),
    })
}

/// `Union[...]` of the distinct types, in their first order. `Union` rather than `|`, which fails at run time
/// between two quoted names.
fn union(types: Vec<String>) -> String {
    let mut distinct: Vec<String> = Vec::new();
    for t in types {
        if !distinct.contains(&t) {
            distinct.push(t);
        }
    }
    if distinct.len() == 1 {
        return distinct.remove(0);
    }
    format!("Union[{}]", distinct.join(", "))
}

fn reference_name(reference: &Value, at: &str) -> Result<String, String> {
    reference
        .as_str()
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
        .map(str::to_owned)
        .ok_or_else(|| format!("{at}: unsupported `$ref` {reference}"))
}

/// A type written as a Python string literal, for the functional `TypedDict` form.
fn quoted(ty: &str) -> String {
    Value::String(ty.to_owned()).to_string()
}

fn docstring(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace("\"\"\"", "'''")
        .trim_end_matches('"')
        .replace('\n', "\n    ")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a class body can declare a field called `name`: an ASCII identifier, not a keyword.
fn is_field_name(name: &str) -> bool {
    let word = |c: char| c == '_' || c.is_ascii_alphanumeric();
    name.chars().all(word)
        && name.chars().next().is_some_and(|c| !c.is_ascii_digit())
        && !is_keyword(name)
}

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "False"
            | "None"
            | "True"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

/// `OPERATIONS`: each operation id with its method and path, in the order of the ids.
fn write_operations(out: &mut String, document: &Value) -> Result<(), String> {
    let paths = document
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("no paths")?;
    let mut operations = Vec::new();
    for (path, item) in paths {
        for method in METHODS {
            let Some(operation) = item.get(method) else {
                continue;
            };
            let id = operation
                .get("operationId")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{method} {path}: no operationId"))?;
            operations.push((id, method.to_uppercase(), path));
        }
    }
    operations.sort_unstable();
    out.push_str("\n\nOPERATIONS: dict[str, tuple[str, str]] = {\n");
    for (id, method, path) in operations {
        let _ = writeln!(out, "    \"{id}\": (\"{method}\", \"{path}\"),");
    }
    out.push_str("}\n");
    Ok(())
}

#[cfg(test)]
#[path = "sdks_tests.rs"]
mod tests;
