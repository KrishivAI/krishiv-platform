// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the engine's dry run of a pipeline says about each dataset.
//!
//! A dry `StartRun` answers one event for each dataset, whose message is `Plan: ` and a JSON object. An engine may
//! leave out facts that a deploy depends on. Those stay unknown here: [`DatasetPlan::member`] names them and makes no
//! member, because a guess would let a deploy pass a check that nothing has answered.

use krishiv_platform_pipelines::seams::{
    AutoCdcFlow, DatasetClass, DatasetColumn, DatasetKind, Decision, Member,
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

/// What a plan's message starts with.
const PLAN: &str = "Plan: ";

/// One dataset, as the engine's message has it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub(crate) struct DatasetPlan {
    /// Its name, with the parts that need quotes in them.
    pub(crate) name: String,
    /// How it differs from the live version.
    pub(crate) change: DatasetClass,
    /// What was decided about its data.
    pub(crate) decision: Option<Decision>,
    /// Why the engine would compute it anew.
    #[serde(default)]
    pub(crate) refresh_reasons: Vec<String>,
    /// What the engine warns about.
    #[serde(default)]
    pub(crate) lints: Vec<String>,
    /// Its columns as Spark's JSON; absent for a dataset that is removed.
    pub(crate) schema: Option<Value>,
    /// What it is.
    pub(crate) kind: Option<DatasetKind>,
    /// The names its flows read.
    pub(crate) reads: Option<Vec<String>>,
    /// Whether it runs code of the user.
    pub(crate) user_code: Option<bool>,
    /// Whether a flow of it is `AUTO CDC`.
    pub(crate) auto_cdc: Option<bool>,
    /// That flow: its type, helper table, keys and order. The deploy is refused without it.
    #[serde(default)]
    pub(crate) auto_cdc_flow: Option<AutoCdcFlow>,
    /// The actions of its data checks.
    pub(crate) check_actions: Option<Vec<String>>,
    /// The connections it reads or writes through.
    pub(crate) connections: Option<Vec<String>>,
    /// Whether its stateful operators are those of the live version.
    pub(crate) operators_match: Option<bool>,
    /// The fingerprint of the whole graph, the same in every plan of one check.
    pub(crate) graph_fingerprint: Option<String>,
    /// The live version the graph was compared with, the same in every plan of one check. `None`: not said;
    /// `Some(None)`: nothing is live.
    #[serde(default, deserialize_with = "said")]
    pub(crate) compared_version: Option<Option<u64>>,
}

/// Keeps a `null` apart from a field that is not there.
fn said<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Option<u64>>, D::Error> {
    Option::deserialize(from).map(Some)
}

/// Why a plan makes no [`Member`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoMember {
    /// The engine did not say these facts.
    Unknown(Vec<&'static str>),
    /// The column at this path has a type that no table of the catalog holds.
    Column(String),
}

/// The dataset that an event's message plans, or `None` for a message about something else.
///
/// # Errors
///
/// The message is a plan that cannot be read.
pub(crate) fn planned(message: &str) -> Result<Option<DatasetPlan>, serde_json::Error> {
    message
        .strip_prefix(PLAN)
        .map(serde_json::from_str)
        .transpose()
}

impl DatasetPlan {
    /// The dataset as the pipelines module takes it.
    ///
    /// Without a word about the operators they count as changed, which only refuses to keep the data.
    pub(crate) fn member(&self) -> Result<Member, NoMember> {
        let mut unknown = Vec::new();
        let kind = known(self.kind.as_ref(), "kind", &mut unknown);
        let reads = known(self.reads.as_ref(), "reads", &mut unknown);
        let user_code = known(self.user_code.as_ref(), "user_code", &mut unknown);
        let auto_cdc = known(self.auto_cdc.as_ref(), "auto_cdc", &mut unknown);
        let check_actions = known(self.check_actions.as_ref(), "check_actions", &mut unknown);
        let connections = known(self.connections.as_ref(), "connections", &mut unknown);
        if self.schema.is_none() && self.change != DatasetClass::Removed {
            unknown.push("schema");
        }
        let (
            Some(kind),
            Some(reads),
            Some(user_code),
            Some(auto_cdc),
            Some(check_actions),
            Some(connections),
            true,
        ) = (
            kind,
            reads,
            user_code,
            auto_cdc,
            check_actions,
            connections,
            unknown.is_empty(),
        )
        else {
            return Err(NoMember::Unknown(unknown));
        };
        let columns = self.schema.as_ref().map_or_else(|| Ok(Vec::new()), columns);
        Ok(Member {
            name: self.name.clone(),
            kind,
            class: self.change,
            operators_match: self.operators_match.unwrap_or(false),
            reasons: self.refresh_reasons.clone(),
            lints: self.lints.clone(),
            columns: columns.map_err(NoMember::Column)?,
            reads,
            user_code,
            check_actions,
            checks: Vec::new(),
            auto_cdc,
            auto_cdc_flow: self.auto_cdc_flow.clone(),
            connections,
        })
    }
}

/// The fact, or its name among the unknown ones.
fn known<T: Clone>(
    fact: Option<&T>,
    name: &'static str,
    unknown: &mut Vec<&'static str>,
) -> Option<T> {
    if fact.is_none() {
        unknown.push(name);
    }
    fact.cloned()
}

/// The columns of a Spark struct, or the path of the one that has no Iceberg type.
fn columns(schema: &Value) -> Result<Vec<DatasetColumn>, String> {
    fields(schema, "")?
        .into_iter()
        .map(|field| {
            Ok(DatasetColumn {
                data_type: iceberg_type(field.of, &field.path)?,
                name: field.name,
                doc: field.doc,
            })
        })
        .collect()
}

/// A field of a Spark struct.
struct Field<'a> {
    name: String,
    path: String,
    of: &'a Value,
    doc: Option<String>,
}

fn fields<'a>(of: &'a Value, at: &str) -> Result<Vec<Field<'a>>, String> {
    let listed = of.get("fields").and_then(Value::as_array);
    listed
        .ok_or_else(|| at.to_owned())?
        .iter()
        .map(|field| {
            let name = field.get("name").and_then(Value::as_str);
            let name = name.ok_or_else(|| at.to_owned())?.to_owned();
            let path = if at.is_empty() {
                name.clone()
            } else {
                format!("{at}.{name}")
            };
            let comment = field.get("metadata").and_then(|m| m.get("comment"));
            Ok(Field {
                of: field.get("type").ok_or_else(|| path.clone())?,
                doc: comment.and_then(Value::as_str).map(str::to_owned),
                name,
                path,
            })
        })
        .collect()
}

/// The Iceberg type that Spark's Iceberg connector writes for a Spark type (`SparkTypeToType`), without field ids.
/// A type that needs a newer table format than the catalog makes, or that Iceberg has none for, is refused.
fn iceberg_type(of: &Value, at: &str) -> Result<Value, String> {
    let refused = || at.to_owned();
    if let Some(word) = of.as_str() {
        let word = match word {
            "byte" | "short" | "integer" => "int",
            "timestamp" => "timestamptz",
            "timestamp_ntz" => "timestamp",
            "boolean" | "long" | "float" | "double" | "date" | "string" | "binary" => word,
            w if w.starts_with("decimal(") => w,
            w if w.starts_with("char(") || w.starts_with("varchar(") => "string",
            _ => return Err(refused()),
        };
        return Ok(json!(word));
    }
    let part = |key: &str, step: &str| {
        iceberg_type(of.get(key).ok_or_else(refused)?, &format!("{at}.{step}"))
    };
    match of.get("type").and_then(Value::as_str) {
        Some("struct") => {
            let made = fields(of, at)?
                .into_iter()
                .map(|field| {
                    let mut made =
                        json!({"name": field.name, "type": iceberg_type(field.of, &field.path)?});
                    if let (Some(doc), Some(made)) = (field.doc, made.as_object_mut()) {
                        made.insert("doc".to_owned(), Value::from(doc));
                    }
                    Ok(made)
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(json!({"type": "struct", "fields": made}))
        }
        Some("array") => Ok(json!({"type": "list", "element": part("elementType", "element")?})),
        Some("map") => Ok(json!({
            "type": "map", "key": part("keyType", "key")?, "value": part("valueType", "value")?,
        })),
        _ => Err(refused()),
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

    use super::*;

    /// What engine build 1 answers for a new dataset.
    fn first_build() -> Value {
        json!({
            "name": "main.sales.daily", "change": "added", "decision": null, "effect": "initial",
            "refresh_reasons": [], "lints": ["no key"], "downstream": false,
            "schema": {"type": "struct", "fields": [
                {"name": "day", "type": "date", "nullable": true, "metadata": {"comment": "UTC"}},
                {"name": "total", "type": "decimal(18,2)", "nullable": true, "metadata": {}},
            ]},
        })
    }

    /// The same with every fact that a deploy needs.
    fn whole() -> Value {
        let mut plan = first_build();
        let facts = json!({
            "kind": "materialized_view", "reads": ["main.sales.orders"], "user_code": false, "auto_cdc": false,
            "check_actions": ["warn"], "connections": [],
        });
        plan.as_object_mut()
            .unwrap()
            .extend(facts.as_object().unwrap().clone());
        plan
    }

    fn read(plan: &Value) -> DatasetPlan {
        planned(&format!("Plan: {plan}")).unwrap().unwrap()
    }

    #[test]
    fn an_auto_cdc_flow_reaches_the_member_as_the_engine_says_it() {
        let mut plan = whole();
        plan["auto_cdc"] = json!(true);
        assert_eq!(read(&plan).member().unwrap().auto_cdc_flow, None);
        plan["auto_cdc_flow"] = json!({"scd_type": 2, "helper_table": "main.sales.h"});
        let flow = read(&plan).member().unwrap().auto_cdc_flow.unwrap();
        assert_eq!(
            (flow.scd_type, flow.helper_table.as_str()),
            (2, "main.sales.h")
        );
        assert_eq!((flow.keys, flow.sequence_by), (Vec::new(), None));
        plan["auto_cdc_flow"]["keys"] = json!(["id"]);
        plan["auto_cdc_flow"]["sequence_by"] = json!("seq");
        let flow = read(&plan).member().unwrap().auto_cdc_flow.unwrap();
        assert_eq!(flow.keys, ["id"]);
        assert_eq!(flow.sequence_by.as_deref(), Some("seq"));
    }

    #[test]
    fn a_message_about_something_else_plans_nothing() {
        assert_eq!(planned("Run is COMPLETED.").unwrap(), None);
    }

    #[test]
    fn a_plan_that_cannot_be_read_is_an_error() {
        assert!(planned("Plan: [").is_err());
        let mut plan = whole();
        plan["change"] = json!("renamed");
        assert!(planned(&format!("Plan: {plan}")).is_err());
    }

    #[test]
    fn facts_the_engine_does_not_say_are_named_and_not_guessed() {
        let plan = read(&first_build());
        assert_eq!(plan.change, DatasetClass::Added);
        assert_eq!(
            plan.member(),
            Err(NoMember::Unknown(vec![
                "kind",
                "reads",
                "user_code",
                "auto_cdc",
                "check_actions",
                "connections",
            ]))
        );
    }

    #[test]
    fn a_version_that_is_null_is_said_and_a_missing_one_is_not() {
        let mut plan = whole();
        assert_eq!(read(&plan).compared_version, None);
        plan["compared_version"] = Value::Null;
        assert_eq!(read(&plan).compared_version, Some(None));
        plan["compared_version"] = json!(3);
        assert_eq!(read(&plan).compared_version, Some(Some(3)));
    }

    #[test]
    fn a_plan_with_every_fact_is_a_member() {
        let member = read(&whole()).member().unwrap();
        assert_eq!(member.kind, DatasetKind::MaterializedView);
        assert_eq!(member.reads, ["main.sales.orders"]);
        assert_eq!(member.lints, ["no key"]);
        assert!(
            !member.operators_match,
            "nothing was said about the operators"
        );
        assert_eq!(member.columns[0].doc.as_deref(), Some("UTC"));
        assert_eq!(member.columns[1].data_type, json!("decimal(18,2)"));
    }

    #[test]
    fn only_a_removed_dataset_may_have_no_schema() {
        let mut plan = whole();
        plan["schema"] = Value::Null;
        assert_eq!(read(&plan).member(), Err(NoMember::Unknown(vec!["schema"])));
        plan["change"] = json!("removed");
        assert_eq!(read(&plan).member().unwrap().columns, []);
    }

    #[test]
    fn spark_types_become_the_types_of_iceberg() {
        for (spark, iceberg) in [
            (json!("short"), json!("int")),
            (json!("long"), json!("long")),
            (json!("timestamp"), json!("timestamptz")),
            (json!("timestamp_ntz"), json!("timestamp")),
            (json!("varchar(3)"), json!("string")),
            (
                json!({"type": "array", "elementType": "integer", "containsNull": true}),
                json!({"type": "list", "element": "int"}),
            ),
            (
                json!({"type": "map", "keyType": "string", "valueType": {"type": "struct", "fields": [
                    {"name": "a", "type": "byte", "nullable": true, "metadata": {"comment": "c"}},
                ]}, "valueContainsNull": true}),
                json!({"type": "map", "key": "string", "value": {"type": "struct", "fields": [
                    {"name": "a", "type": "int", "doc": "c"},
                ]}}),
            ),
        ] {
            assert_eq!(iceberg_type(&spark, "c"), Ok(iceberg), "{spark}");
        }
    }

    #[test]
    fn a_type_without_one_in_iceberg_is_refused_with_its_path() {
        let mut plan = whole();
        plan["schema"]["fields"][0]["type"] = json!({"type": "struct", "fields": [
            {"name": "took", "type": "interval day to second", "nullable": true, "metadata": {}},
        ]});
        assert_eq!(
            read(&plan).member(),
            Err(NoMember::Column("day.took".to_owned()))
        );
        for spark in ["void", "variant"] {
            assert_eq!(iceberg_type(&json!(spark), "c"), Err("c".to_owned()));
        }
    }
}
