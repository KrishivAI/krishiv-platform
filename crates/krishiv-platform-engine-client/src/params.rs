// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's parameters as the statement path sends them: named (`:name`) or positional (`?`), each value a
//! Spark literal of one type. The engine binds them as values (Spark Connect `SQL.named_arguments` and
//! `pos_arguments`); nothing is spliced into the text. Their `Debug` names types and counts, never values: a value
//! can be as private as a statement's text.
//!
//! The types are `krishiv_platform_types`'s; the traits here write them as Spark Connect messages.

pub use krishiv_platform_types::{ParamType, ParamValue, Parameters};

use crate::proto::{
    ArrayType, DataType, DecimalType, Expression, Literal, LiteralArray, LiteralDecimal,
    NamedArgument, PlainType, Sql,
};

/// A parameter type as Spark Connect writes it.
pub trait TypeProto {
    /// The type as Spark Connect writes it.
    fn proto(&self) -> DataType;
}

impl TypeProto for ParamType {
    fn proto(&self) -> DataType {
        let plain = Some(PlainType::default());
        let mut t = DataType::default();
        match self {
            Self::Void => t.null = plain,
            Self::Boolean => t.boolean = plain,
            Self::Int => t.integer = plain,
            Self::BigInt => t.long = plain,
            Self::Double => t.double = plain,
            Self::Decimal { precision, scale } => {
                t.decimal = Some(DecimalType {
                    scale: Some(i32::from(*scale)),
                    precision: Some(i32::from(*precision)),
                });
            }
            Self::String => t.string = Some(crate::proto::StringType::default()),
            Self::Date => t.date = plain,
            Self::Timestamp => t.timestamp = plain,
            Self::TimestampNtz => t.timestamp_ntz = plain,
            Self::Array(element) => {
                t.array = Some(ArrayType {
                    element_type: Some(Box::new(element.proto())),
                    contains_null: true,
                });
            }
        }
        t
    }
}

/// A parameter value as Spark Connect writes it.
pub trait ValueProto {
    /// The value as a Spark Connect literal. An array carries its type twice: the element type in the array
    /// message (which every engine reads) and the whole type in `data_type` (Spark 4.1's form).
    fn literal(&self) -> Literal;
    /// An element's literal: typed by its array, so without a `data_type` of its own (the engine refuses a nested
    /// type that disagrees, and a nested array's type is in its parent's).
    fn nested(&self) -> Literal {
        let mut l = self.literal();
        l.data_type = None;
        l
    }
    /// The value as a literal expression.
    fn expression(&self) -> Expression {
        Expression {
            literal: Some(self.literal()),
            ..Expression::default()
        }
    }
}

impl ValueProto for ParamValue {
    fn literal(&self) -> Literal {
        let mut l = Literal::default();
        match self {
            Self::Null(t) => l.null = Some(t.proto()),
            Self::Boolean(v) => l.boolean = Some(*v),
            Self::Int(v) => l.integer = Some(*v),
            Self::BigInt(v) => l.long = Some(*v),
            Self::Double(v) => l.double = Some(*v),
            Self::Decimal {
                digits,
                precision,
                scale,
            } => {
                l.decimal = Some(LiteralDecimal {
                    value: digits.clone(),
                    precision: Some(i32::from(*precision)),
                    scale: Some(i32::from(*scale)),
                });
            }
            Self::String(v) => l.string = Some(v.clone()),
            Self::Date(v) => l.date = Some(*v),
            Self::Timestamp(v) => l.timestamp = Some(*v),
            Self::TimestampNtz(v) => l.timestamp_ntz = Some(*v),
            Self::Array { element, values } => {
                l.array = Some(LiteralArray {
                    element_type: Some(element.proto()),
                    elements: values.iter().map(ValueProto::nested).collect(),
                });
                l.data_type = Some(self.kind().proto());
            }
        }
        l
    }
}

/// A statement's parameters as a Spark Connect `SQL` relation.
pub trait SqlProto {
    /// The `SQL` relation of `query` with these parameters.
    fn sql(&self, query: &str) -> Sql;
}

impl SqlProto for Parameters {
    fn sql(&self, query: &str) -> Sql {
        let mut sql = Sql {
            query: query.to_owned(),
            ..Sql::default()
        };
        match self {
            Self::None => {}
            Self::Named(values) => {
                sql.named_arguments = values
                    .iter()
                    .map(|(name, value)| NamedArgument {
                        key: name.clone(),
                        value: Some(value.expression()),
                    })
                    .collect();
            }
            Self::Positional(values) => {
                sql.pos_arguments = values.iter().map(ValueProto::expression).collect();
            }
        }
        sql
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_values_become_named_arguments_and_an_array_is_typed_twice() -> Result<(), String> {
        let p = Parameters::Named(vec![
            ("n".into(), ParamValue::BigInt(7)),
            (
                "days".into(),
                ParamValue::Array {
                    element: ParamType::Date,
                    values: vec![ParamValue::Date(1), ParamValue::Null(ParamType::Date)],
                },
            ),
        ]);
        let sql = p.sql("SELECT :n, :days");
        assert_eq!(sql.query, "SELECT :n, :days");
        assert!(sql.pos_arguments.is_empty());
        let [n, days] = sql.named_arguments.as_slice() else {
            return Err(format!("two arguments: {}", sql.named_arguments.len()));
        };
        assert_eq!(n.key, "n");
        let literal = |a: &NamedArgument| a.value.as_ref().and_then(|e| e.literal.clone());
        assert_eq!(literal(n).and_then(|l| l.long), Some(7));
        let days_literal = literal(days).unwrap_or_default();
        let array = days_literal.array.clone().unwrap_or_default();
        let date = ParamType::Date.proto();
        assert_eq!(array.element_type, Some(date.clone()));
        assert_eq!(array.elements.len(), 2);
        assert_eq!(array.elements[0].date, Some(1));
        assert_eq!(array.elements[1].null, Some(date.clone()));
        assert!(array.elements.iter().all(|e| e.data_type.is_none()));
        let whole = days_literal
            .data_type
            .and_then(|t| t.array)
            .unwrap_or_default();
        assert_eq!(whole.element_type.as_deref(), Some(&date));
        assert!(whole.contains_null);
        Ok(())
    }

    #[test]
    fn positional_values_keep_their_order() {
        let p = Parameters::Positional(vec![
            ParamValue::String("a".into()),
            ParamValue::Boolean(false),
        ]);
        let sql = p.sql("SELECT ?, ?");
        assert!(sql.named_arguments.is_empty());
        let literals: Vec<Literal> = sql
            .pos_arguments
            .into_iter()
            .filter_map(|e| e.literal)
            .collect();
        assert_eq!(literals[0].string.as_deref(), Some("a"));
        assert_eq!(literals[1].boolean, Some(false));
        assert!(Parameters::None.sql("SELECT 1").pos_arguments.is_empty());
    }

    #[test]
    fn debug_shows_names_and_types_never_values() {
        let p = Parameters::Named(vec![
            ("secret".into(), ParamValue::String("hunter2".into())),
            (
                "amount".into(),
                ParamValue::Decimal {
                    digits: "12.50".into(),
                    precision: 10,
                    scale: 2,
                },
            ),
        ]);
        let text = format!("{p:?}");
        assert!(text.contains("secret") && text.contains("String"), "{text}");
        assert!(
            !text.contains("hunter2") && !text.contains("12.50"),
            "{text}"
        );
    }
}
