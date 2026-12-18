// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A statement's parameters: named (`:name`) or positional (`?`), each value a Spark literal of one type. The engine
//! binds them as values; nothing is spliced into the text. Their `Debug` names types and counts, never values: a
//! value can be as private as a statement's text. The engine client writes them as Spark Connect messages.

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
