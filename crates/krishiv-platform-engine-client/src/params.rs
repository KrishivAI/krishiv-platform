// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's parameters as the statement path sends them: named (`:name`) or positional (`?`), each value a
//! Spark literal of one type. The engine binds them as values (Spark Connect `SQL.named_arguments` and
//! `pos_arguments`); nothing is spliced into the text. Their `Debug` names types and counts, never values: a value
//! can be as private as a statement's text.

use crate::proto::{
    ArrayType, DataType, DecimalType, Expression, Literal, LiteralArray, LiteralDecimal,
    NamedArgument, PlainType, Sql,
};

/// A parameter's Spark type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamType {
    /// `VOID`: the type of an untyped `null`.
    Void,
    /// `BOOLEAN`.
    Boolean,
    /// `INT`.
    Int,
    /// `BIGINT`.
    BigInt,
    /// `DOUBLE`.
    Double,
    /// `DECIMAL(precision, scale)`.
    Decimal {
        /// Digits in all, 1 to 38.
        precision: u8,
        /// Digits after the point, at most `precision`.
        scale: u8,
    },
    /// `STRING`.
    String,
    /// `DATE`.
    Date,
    /// `TIMESTAMP` (an instant).
    Timestamp,
    /// `TIMESTAMP_NTZ` (a wall clock without a zone).
    TimestampNtz,
    /// `ARRAY<element>`, elements may be null.
    Array(Box<ParamType>),
}

impl ParamType {
    /// The type as Spark Connect writes it.
    #[must_use]
    pub fn proto(&self) -> DataType {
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

/// One parameter's value, already checked against its type.
#[derive(Clone, PartialEq)]
pub enum ParamValue {
    /// A null of this type.
    Null(ParamType),
    /// `BOOLEAN`.
    Boolean(bool),
    /// `INT`.
    Int(i32),
    /// `BIGINT`.
    BigInt(i64),
    /// `DOUBLE`.
    Double(f64),
    /// `DECIMAL(precision, scale)`: the digits as text (a sign, digits, at most one point), within the type.
    Decimal {
        /// The value's text.
        digits: String,
        /// The type's precision.
        precision: u8,
        /// The type's scale.
        scale: u8,
    },
    /// `STRING`.
    String(String),
    /// `DATE`: days since 1970-01-01.
    Date(i32),
    /// `TIMESTAMP`: microseconds since the epoch.
    Timestamp(i64),
    /// `TIMESTAMP_NTZ`: microseconds since 1970-01-01T00:00 of a wall clock.
    TimestampNtz(i64),
    /// `ARRAY<element>`; each value is of `element` or a null.
    Array {
        /// The element type.
        element: ParamType,
        /// The elements, in order.
        values: Vec<ParamValue>,
    },
}

impl ParamValue {
    /// The value's type.
    #[must_use]
    pub fn kind(&self) -> ParamType {
        match self {
            Self::Null(t) => t.clone(),
            Self::Boolean(_) => ParamType::Boolean,
            Self::Int(_) => ParamType::Int,
            Self::BigInt(_) => ParamType::BigInt,
            Self::Double(_) => ParamType::Double,
            Self::Decimal {
                precision, scale, ..
            } => ParamType::Decimal {
                precision: *precision,
                scale: *scale,
            },
            Self::String(_) => ParamType::String,
            Self::Date(_) => ParamType::Date,
            Self::Timestamp(_) => ParamType::Timestamp,
            Self::TimestampNtz(_) => ParamType::TimestampNtz,
            Self::Array { element, .. } => ParamType::Array(Box::new(element.clone())),
        }
    }

    /// The value as a Spark Connect literal. An array carries its type twice: the element type in the array
    /// message (which every engine reads) and the whole type in `data_type` (Spark 4.1's form).
    #[must_use]
    pub fn literal(&self) -> Literal {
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
                    elements: values.iter().map(Self::nested).collect(),
                });
                l.data_type = Some(self.kind().proto());
            }
        }
        l
    }

    /// An element's literal: typed by its array, so without a `data_type` of its own (the engine refuses a nested
    /// type that disagrees, and a nested array's type is in its parent's).
    fn nested(&self) -> Literal {
        let mut l = self.literal();
        l.data_type = None;
        l
    }

    fn expression(&self) -> Expression {
        Expression {
            literal: Some(self.literal()),
        }
    }
}

impl std::fmt::Debug for ParamValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Null(t) => write!(f, "Null({t:?})"),
            Self::Array { element, values } => write!(f, "Array<{element:?}>[{}]", values.len()),
            other => write!(f, "{:?}", other.kind()),
        }
    }
}

/// A statement's parameters: none, named, or positional (Spark refuses a statement with both).
#[derive(Clone, Default, PartialEq)]
pub enum Parameters {
    /// No parameters.
    #[default]
    None,
    /// By name, each bound to `:name`; names are unique.
    Named(Vec<(String, ParamValue)>),
    /// By position, bound to the `?` markers in order.
    Positional(Vec<ParamValue>),
}

impl Parameters {
    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::None => true,
            Self::Named(v) => v.is_empty(),
            Self::Positional(v) => v.is_empty(),
        }
    }

    /// The `SQL` relation of `query` with these parameters.
    #[must_use]
    pub fn sql(&self, query: &str) -> Sql {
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
                sql.pos_arguments = values.iter().map(ParamValue::expression).collect();
            }
        }
        sql
    }
}

impl std::fmt::Debug for Parameters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Named(values) => f
                .debug_map()
                .entries(values.iter().map(|(name, value)| (name, value)))
                .finish(),
            Self::Positional(values) => f.debug_list().entries(values).finish(),
        }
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
