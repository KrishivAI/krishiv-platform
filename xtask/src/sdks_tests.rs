// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
use serde_json::json;

use super::*;

fn module(schemas: Value) -> Result<String, String> {
    python(&json!({
        "components": {"schemas": schemas},
        "paths": {"/a/{id}:go": {"post": {"operationId": "go"}}, "/a": {"get": {"operationId": "all"}}},
    }))
}

#[test]
fn an_object_is_a_typed_dict_with_required_and_optional_fields() -> Result<(), String> {
    let text = module(json!({"A": {
        "type": "object",
        "required": ["id"],
        "properties": {
            "id": {"type": "string"},
            "n": {"type": ["integer", "null"]},
            "b": {"type": "array", "items": {"$ref": "#/components/schemas/A"}},
        },
    }}))?;
    assert!(text.contains("class A(TypedDict):\n"));
    assert!(text.contains("    id: Required[str]\n"));
    assert!(text.contains("    n: NotRequired[Union[int, None]]\n"));
    assert!(text.contains("    b: NotRequired[list[\"A\"]]\n"));
    Ok(())
}

#[test]
fn an_open_value_takes_the_known_values_and_any_string() -> Result<(), String> {
    let text = module(json!({"State": {"anyOf": [
        {"type": "string", "enum": ["on", "off"]},
        {"type": "string"},
    ], "x-krishiv-open": true}}))?;
    assert!(text.contains("State: TypeAlias = Union[Literal[\"on\", \"off\"], str]\n"));
    Ok(())
}

#[test]
fn a_keyword_field_takes_the_functional_form() -> Result<(), String> {
    let text =
        module(json!({"A": {"type": "object", "properties": {"from": {"type": "string"}}}}))?;
    assert!(
        text.contains(
            "A = TypedDict(\n    \"A\",\n    {\n        \"from\": \"NotRequired[str]\",\n"
        )
    );
    Ok(())
}

#[test]
fn a_field_that_is_no_identifier_takes_the_functional_form() -> Result<(), String> {
    for field in ["read.only", "read-only", "2nd", ""] {
        let text =
            module(json!({"A": {"type": "object", "properties": {field: {"type": "string"}}}}))?;
        let entry = format!("A = TypedDict(\n    \"A\",\n    {{\n        \"{field}\": ");
        assert!(text.contains(&entry), "{field}: {text}");
    }
    let plain =
        module(json!({"A": {"type": "object", "properties": {"_r2": {"type": "string"}}}}))?;
    assert!(plain.contains("    _r2: NotRequired[str]\n"));
    Ok(())
}

#[test]
fn operations_are_listed_in_the_order_of_their_ids() -> Result<(), String> {
    let text = module(json!({}))?;
    assert!(text.ends_with(
        "OPERATIONS: dict[str, tuple[str, str]] = {\n    \"all\": (\"GET\", \"/a\"),\n    \"go\": (\"POST\", \"/a/{id}:go\"),\n}\n"
    ));
    Ok(())
}

#[test]
fn a_lists_length_does_not_change_its_type() -> Result<(), String> {
    let list = json!({"type": "array", "items": {"type": "string"}});
    let mut limited = list.clone();
    limited["minItems"] = json!(1);
    limited["maxItems"] = json!(5);
    assert_eq!(module(json!({"A": limited}))?, module(json!({"A": list}))?);
    Ok(())
}

#[test]
fn an_unknown_keyword_or_type_is_an_error() {
    let keyword = module(json!({"A": {"type": "string", "const": "x"}}));
    assert_eq!(keyword, Err("A: unknown schema keyword `const`".to_owned()));
    let ty = module(json!({"A": {"type": "uuid"}}));
    assert_eq!(ty, Err("A: unknown type `uuid`".to_owned()));
}

#[test]
fn a_null_in_an_enum_is_none() -> Result<(), String> {
    let text = module(json!({"A": {"type": ["string", "null"], "enum": ["x", null]}}))?;
    assert!(text.contains("A: TypeAlias = Union[Literal[\"x\", None], None]\n"));
    Ok(())
}

#[test]
fn a_base_is_written_before_its_child() -> Result<(), String> {
    let text = module(json!({
        "A": {"allOf": [{"$ref": "#/components/schemas/B"}, {"properties": {"x": {"type": "string"}}}]},
        "B": {"type": "object", "properties": {"y": {"type": "string"}}},
    }))?;
    assert!(text.find("class B(TypedDict):") < text.find("class A(B):"));
    assert!(text.contains("class A(B):"));
    Ok(())
}

#[test]
fn a_shape_that_would_be_typed_wrongly_is_an_error() {
    let inside = module(json!({"A": {"type": "object", "properties": {"x": {"allOf": []}}}}));
    assert_eq!(inside, Err("A.x: an `allOf` inside a schema".to_owned()));
    let beside = module(json!({"A": {"properties": {}, "allOf": []}}));
    assert_eq!(beside, Err("A: `properties` beside `allOf`".to_owned()));
}

#[test]
fn a_tuple_is_a_list_of_its_positions_types() -> Result<(), String> {
    let pair = |a: &str, b: &str| json!({"A": {"type": "array", "items": false, "prefixItems": [{"type": a}, {"type": b}]}});
    assert!(module(pair("string", "string"))?.contains("A: TypeAlias = list[str]\n"));
    assert!(module(pair("string", "integer"))?.contains("A: TypeAlias = list[Union[str, int]]\n"));
    let open =
        module(json!({"A": {"type": "array", "items": {"type": "string"}, "prefixItems": []}}));
    assert_eq!(
        open,
        Err("A: `prefixItems` in a shape with no type".to_owned())
    );
    Ok(())
}

#[test]
fn the_variants_of_a_tagged_union_are_classes() -> Result<(), String> {
    let variant = |tag: &str, field: &str| {
        json!({
            "type": "object",
            "required": ["type", field],
            "properties": {"type": {"type": "string", "enum": [tag]}, field: {"type": "string"}},
        })
    };
    let source = json!({"oneOf": [variant("saved_query", "name"), variant("sql", "sql")]});
    let text = module(json!({"Source": source.clone()}))?;
    assert!(
        text.contains("class SourceSavedQuery(TypedDict):"),
        "{text}"
    );
    assert!(
        text.contains("Source: TypeAlias = Union[\"SourceSavedQuery\", \"SourceSql\"]\n"),
        "{text}"
    );
    assert!(text.contains("    \"SourceSql\",\n"), "{text}");

    let taken = module(json!({"Source": source, "SourceSql": {"type": "string"}}));
    assert_eq!(
        taken,
        Err("Source: its variant `SourceSql` is a schema's name too".to_owned())
    );
    Ok(())
}
