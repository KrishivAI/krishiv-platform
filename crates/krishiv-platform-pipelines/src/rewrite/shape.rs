// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The messages of a flow's plan, field by field (Spark Connect 4.2 and 4.3).
//!
//! A field that is not in this table is refused: a new kind of relation could read a table that nobody sees.

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Holds {
    /// Nothing that names a table; its bytes stay.
    Plain,
    /// A message that may hold a read further down.
    Message(Kind),
    /// Code that the platform cannot look into; its bytes stay, and the plan says so.
    Code,
}

/// The messages that can hold a read. Those a flow is refused for are not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Relation,
    Read,
    RelationChanges,
    Sql,
    WithRelations,
    TableFunction,
    Expression,
    ExpressionString,
    /// An entry of a map from a string to an expression.
    NamedExpression,
    /// A message whose fields the table below gives.
    Fields(&'static [(u32, Holds)]),
}

const P: Holds = Holds::Plain;
const R: Holds = Holds::Message(Kind::Relation);
const E: Holds = Holds::Message(Kind::Expression);
const FUNCTION: Holds = of(&[(1, P), (2, P), (3, E), (4, C), (5, C), (6, C), (7, P)]);
const C: Holds = Holds::Code;
const ORDER: Holds = of(&[(1, E), (2, P), (3, P)]);
const ALIAS: Holds = of(&[(1, E), (2, P), (3, P)]);
/// One input and up to eight plain fields.
const INPUT: Holds = of(&[
    (1, R),
    (2, P),
    (3, P),
    (4, P),
    (5, P),
    (6, P),
    (7, P),
    (8, P),
]);

const fn of(fields: &'static [(u32, Holds)]) -> Holds {
    Holds::Message(Kind::Fields(fields))
}

const RELATION: &[(u32, Holds)] = &[
    (1, P),
    (2, Holds::Message(Kind::Read)),
    // Project
    (3, of(&[(1, R), (3, E)])),
    // Filter
    (4, of(&[(1, R), (2, E)])),
    // Join
    (5, of(&[(1, R), (2, R), (3, E), (4, P), (5, P), (6, P)])),
    // SetOperation
    (6, of(&[(1, R), (2, R), (3, P), (4, P), (5, P), (6, P)])),
    // Sort
    (7, of(&[(1, R), (2, ORDER), (3, P)])),
    // Limit
    (8, of(&[(1, R), (2, P)])),
    // Aggregate, with its pivot and grouping sets
    (
        9,
        of(&[
            (1, R),
            (2, P),
            (3, E),
            (4, E),
            (5, of(&[(1, E), (2, P)])),
            (6, of(&[(1, E)])),
        ]),
    ),
    (10, Holds::Message(Kind::Sql)),
    // LocalRelation
    (11, P),
    // Sample
    (12, INPUT),
    // Offset
    (13, INPUT),
    // Deduplicate
    (14, INPUT),
    // Range
    (15, P),
    // SubqueryAlias
    (16, of(&[(1, R), (2, P), (3, P)])),
    // Repartition
    (17, INPUT),
    // ToDF
    (18, INPUT),
    // WithColumnsRenamed
    (19, INPUT),
    // Drop
    (21, of(&[(1, R), (2, E), (3, P)])),
    // Tail
    (22, INPUT),
    // WithColumns
    (23, of(&[(1, R), (2, ALIAS)])),
    // Hint
    (24, of(&[(1, R), (2, P), (3, E)])),
    // Unpivot
    (
        25,
        of(&[(1, R), (2, E), (3, of(&[(1, E)])), (4, P), (5, P)]),
    ),
    // ToSchema
    (26, INPUT),
    // RepartitionByExpression
    (27, of(&[(1, R), (2, E), (3, P)])),
    // MapPartitions
    (28, of(&[(1, R), (2, FUNCTION), (3, P), (4, P)])),
    // CollectMetrics
    (29, of(&[(1, R), (2, P), (3, E)])),
    // Parse
    (30, INPUT),
    // GroupMap
    (
        31,
        of(&[
            (1, R),
            (2, E),
            (3, FUNCTION),
            (4, E),
            (5, R),
            (6, E),
            (7, P),
            (8, P),
            (9, P),
            (10, P),
            (11, P),
        ]),
    ),
    // CoGroupMap
    (
        32,
        of(&[
            (1, R),
            (2, E),
            (3, R),
            (4, E),
            (5, FUNCTION),
            (6, E),
            (7, E),
        ]),
    ),
    // WithWatermark
    (33, INPUT),
    // ApplyInPandasWithState
    (
        34,
        of(&[
            (1, R),
            (2, E),
            (3, FUNCTION),
            (4, P),
            (5, P),
            (6, P),
            (7, P),
        ]),
    ),
    // AsOfJoin
    (
        39,
        of(&[
            (1, R),
            (2, R),
            (3, E),
            (4, E),
            (5, E),
            (6, P),
            (7, P),
            (8, E),
            (9, P),
            (10, P),
        ]),
    ),
    (41, Holds::Message(Kind::WithRelations)),
    // Transpose
    (42, of(&[(1, R), (2, E)])),
    (43, Holds::Message(Kind::TableFunction)),
    // LateralJoin
    (44, of(&[(1, R), (2, R), (3, E), (4, P)])),
    (46, Holds::Message(Kind::RelationChanges)),
    // NearestByJoin
    (
        47,
        of(&[(1, R), (2, R), (3, E), (4, P), (5, P), (6, P), (7, P)]),
    ),
    // Zip
    (48, of(&[(1, R), (2, R)])),
    // NAFill, NADrop, NAReplace
    (90, INPUT),
    (91, INPUT),
    (92, INPUT),
    // The statistics
    (100, INPUT),
    (101, INPUT),
    (102, INPUT),
    (103, INPUT),
    (104, INPUT),
    (105, INPUT),
    (106, INPUT),
    (107, of(&[(1, R), (2, E), (3, P), (5, P)])),
];

/// A bound of a window's frame.
const BOUND: Holds = of(&[(1, P), (2, P), (3, E)]);

const EXPRESSION: &[(u32, Holds)] = &[
    // Literal, UnresolvedAttribute
    (1, P),
    (2, P),
    // UnresolvedFunction. Field 4 is sent only for a function that somebody registered.
    (3, of(&[(1, P), (2, E), (3, P), (4, C), (5, P)])),
    (4, Holds::Message(Kind::ExpressionString)),
    // UnresolvedStar
    (5, P),
    (6, ALIAS),
    // Cast
    (7, of(&[(1, E), (2, P), (3, P), (4, P)])),
    // UnresolvedRegex
    (8, P),
    (9, ORDER),
    // LambdaFunction
    (10, of(&[(1, E), (2, P)])),
    // Window
    (
        11,
        of(&[
            (1, E),
            (2, E),
            (3, ORDER),
            (4, of(&[(1, P), (2, BOUND), (3, BOUND)])),
        ]),
    ),
    // UnresolvedExtractValue
    (12, of(&[(1, E), (2, E)])),
    // UpdateFields
    (13, of(&[(1, E), (2, P), (3, E)])),
    // UnresolvedNamedLambdaVariable
    (14, P),
    (15, FUNCTION),
    // CallFunction: by its registered name
    (16, of(&[(1, C), (2, E)])),
    // NamedArgumentExpression
    (17, of(&[(1, P), (2, E)])),
    // ExpressionCommon
    (18, P),
    // TypedAggregateExpression
    (20, C),
    // SubqueryExpression: its plan is among the references of WithRelations
    (
        21,
        of(&[
            (1, P),
            (2, P),
            (3, of(&[(1, E), (2, ORDER), (3, P)])),
            (4, E),
        ]),
    ),
    // DirectShufflePartitionID
    (22, of(&[(1, E)])),
];

impl Kind {
    /// What field `number` holds, or `None` for a field that is refused.
    pub(super) fn field(self, number: u32) -> Option<Holds> {
        let table = match self {
            Self::Relation => RELATION,
            Self::Expression => EXPRESSION,
            Self::Fields(table) => table,
            Self::NamedExpression | Self::TableFunction => &[(1, P), (2, E)],
            // Their readers know them field by field.
            Self::Read
            | Self::RelationChanges
            | Self::Sql
            | Self::WithRelations
            | Self::ExpressionString => &[],
        };
        table
            .iter()
            .find(|(known, _)| *known == number)
            .map(|(_, holds)| *holds)
    }
}

/// What a relation is called in the reason of a refusal.
pub(super) fn relation_name(number: u32) -> Option<&'static str> {
    Some(match number {
        36 | 45 => "local data that was cached in the session",
        37 => "a data frame that was cached in the session",
        38 => "a Python table function",
        40 => "a Python data source",
        200 => "a list from the catalog",
        300 => "a machine learning model",
        998 => "an extension",
        _ => return None,
    })
}

/// The table functions that read no table.
pub(super) fn reads_no_table(function: &str) -> bool {
    [
        "collations",
        "explode",
        "explode_outer",
        "inline",
        "inline_outer",
        "json_tuple",
        "posexplode",
        "posexplode_outer",
        "range",
        "sql_keywords",
        "stack",
        "variant_explode",
        "variant_explode_outer",
    ]
    .contains(&function.to_ascii_lowercase().as_str())
}
