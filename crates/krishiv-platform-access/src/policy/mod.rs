// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the policies of the tags on a table come to for one principal (design `platform-id2-governed-tags.md`
//! section 4.1): [`applying`] picks the policies, [`combine`] writes the one row filter and the one mask per column
//! that an engine takes. Both are pure.
//!
//! **Which value counts.** A tag on a catalog or a schema applies to the tables below it, and the assignment
//! nearest to the table gives the tag's value there. A row filter is for a table, so a tag on a column brings none;
//! a mask is for a column, so a tag on the table brings none.
//!
//! **Several policies.** Row filters are joined with `OR`: a row that one of them admits is shown. Two masks on one
//! column have no answer that both owners asked for, so the table is refused ([`Outcome::Deny`]) and the refusal
//! names both. An expression that no longer passes [`expression::check`] refuses the table as well.

pub(crate) mod blocks;
pub mod dependents;
pub mod expression;
pub mod read;

use std::collections::{BTreeMap, BTreeSet};

pub use expression::Kind;
use uuid::Uuid;

/// A tag's policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Its id.
    pub id: Uuid,
    /// The tag it belongs to.
    pub tag: Uuid,
    /// The value it is for; `None` for every value, and for the tag without one.
    pub value: Option<String>,
    /// A mask or a row filter.
    pub kind: Kind,
    /// Its SQL.
    pub expression: String,
    /// The teams it does not apply to.
    pub except_teams: Vec<Uuid>,
}

/// A tag on a node of a table's path, or on one of the table's columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    /// The tag.
    pub tag: Uuid,
    /// Its value there; empty for a tag without one.
    pub value: String,
    /// Where it is.
    pub on: On,
}

/// Where a tag is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum On {
    /// A node of the path; 0 is the one furthest from the table.
    Node(usize),
    /// A column of the table, by its stored name.
    Column(String),
}

/// A policy that applies, and to what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied<'a> {
    /// The policy.
    pub policy: &'a Policy,
    /// The column a mask is for; `None` for a row filter.
    pub column: Option<&'a str>,
}

/// The policies of `policies` that the tags in `carried` bring to a principal in `teams`, by policy id.
#[must_use]
pub fn applying<'a>(
    carried: &'a [Carried],
    policies: &'a [Policy],
    teams: &BTreeSet<Uuid>,
) -> Vec<Applied<'a>> {
    // The nearest assignment of each tag on the path.
    let mut nearest: BTreeMap<Uuid, (usize, &str)> = BTreeMap::new();
    for one in carried {
        if let On::Node(at) = one.on {
            let held = nearest.entry(one.tag).or_insert((at, &one.value));
            if at > held.0 {
                *held = (at, &one.value);
            }
        }
    }
    let for_value =
        |policy: &Policy, value: &str| policy.value.as_deref().is_none_or(|wanted| wanted == value);
    let mut out = Vec::new();
    for policy in policies {
        if policy.except_teams.iter().any(|t| teams.contains(t)) {
            continue;
        }
        match policy.kind {
            Kind::RowFilter => {
                let held = nearest.get(&policy.tag);
                if held.is_some_and(|(_, value)| for_value(policy, value)) {
                    out.push(Applied {
                        policy,
                        column: None,
                    });
                }
            }
            Kind::Mask => out.extend(carried.iter().filter_map(|one| match &one.on {
                On::Column(name) if one.tag == policy.tag && for_value(policy, &one.value) => {
                    Some(Applied {
                        policy,
                        column: Some(name),
                    })
                }
                _ => None,
            })),
        }
    }
    out.sort_by_key(|a| (a.policy.id, a.column));
    out
}

/// The one policy an engine applies to a table for a principal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowColumnPolicy {
    /// A boolean over the table's columns; `None` shows every row.
    pub row_filter: Option<String>,
    /// The value to show for a column, by the column's stored name.
    pub column_masks: BTreeMap<String, String>,
}

/// What the policies on a table come to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No policy applies.
    Allow,
    /// Allowed with this policy.
    AllowWith(RowColumnPolicy),
    /// Refused.
    Deny(Refused),
}

/// Why the policies on a table refuse it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// One column has more than one mask.
    TwoMasks {
        /// The column.
        column: String,
        /// The policies with a mask on it.
        policies: Vec<Uuid>,
    },
    /// A policy's stored expression is not one [`expression::check`] takes.
    Expression {
        /// The policy.
        policy: Uuid,
        /// What is wrong with it.
        problem: expression::Problem,
    },
    /// A policy on a source blocks this table of a pipeline until its block is released.
    Blocked {
        /// The policy.
        policy: Uuid,
    },
}

/// What `applied` comes to for a principal in the teams named `groups`.
#[must_use]
pub fn combine(applied: &[Applied<'_>], groups: &[String]) -> Outcome {
    if applied.is_empty() {
        return Outcome::Allow;
    }
    let mut filters = Vec::new();
    let mut masks: BTreeMap<&str, Vec<&Policy>> = BTreeMap::new();
    for one in applied {
        match one.column {
            None => filters.push(one.policy),
            Some(column) => masks.entry(column).or_default().push(one.policy),
        }
    }
    if let Some((column, on)) = masks.iter().find(|(_, on)| on.len() > 1) {
        return Outcome::Deny(Refused::TwoMasks {
            column: (*column).to_owned(),
            policies: on.iter().map(|p| p.id).collect(),
        });
    }
    let written = |policy: &Policy, column: &str| {
        expression::specialize(policy.kind, &policy.expression, column, groups).map_err(|problem| {
            Refused::Expression {
                policy: policy.id,
                problem,
            }
        })
    };
    let policy = || -> Result<RowColumnPolicy, Refused> {
        let mut any = Vec::with_capacity(filters.len());
        for filter in &filters {
            any.push(format!("({})", written(filter, "")?));
        }
        let mut column_masks = BTreeMap::new();
        for (column, on) in &masks {
            for mask in on {
                column_masks.insert((*column).to_owned(), written(mask, column)?);
            }
        }
        Ok(RowColumnPolicy {
            row_filter: (!any.is_empty()).then(|| any.join(" OR ")),
            column_masks,
        })
    };
    match policy() {
        Ok(policy) => Outcome::AllowWith(policy),
        Err(refused) => Outcome::Deny(refused),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PII: Uuid = Uuid::from_u128(1);
    const REGION: Uuid = Uuid::from_u128(2);
    const PRIVACY: Uuid = Uuid::from_u128(3);

    fn policy(id: u128, tag: Uuid, value: Option<&str>, kind: Kind, expression: &str) -> Policy {
        Policy {
            id: Uuid::from_u128(id),
            tag,
            value: value.map(str::to_owned),
            kind,
            expression: expression.to_owned(),
            except_teams: vec![PRIVACY],
        }
    }

    fn carried(tag: Uuid, value: &str, on: On) -> Carried {
        Carried {
            tag,
            value: value.to_owned(),
            on,
        }
    }

    fn column(name: &str) -> On {
        On::Column(name.to_owned())
    }

    fn outcome(carried: &[Carried], policies: &[Policy], teams: &[Uuid]) -> Outcome {
        let teams = teams.iter().copied().collect();
        combine(&applying(carried, policies, &teams), &["eu".to_owned()])
    }

    fn with(row_filter: Option<&str>, masks: &[(&str, &str)]) -> Outcome {
        Outcome::AllowWith(RowColumnPolicy {
            row_filter: row_filter.map(str::to_owned),
            column_masks: masks
                .iter()
                .map(|(c, m)| ((*c).to_owned(), (*m).to_owned()))
                .collect(),
        })
    }

    #[test]
    fn the_table_of_cases() {
        let mask = policy(10, PII, None, Kind::Mask, "sha2(col, 256)");
        let high = policy(11, PII, Some("high"), Kind::Mask, "'***'");
        let mine = policy(
            12,
            REGION,
            None,
            Kind::RowFilter,
            "owner = current_user() or a",
        );
        let ours = policy(
            13,
            REGION,
            Some("eu"),
            Kind::RowFilter,
            "array_contains(:groups, r)",
        );
        let cases: Vec<(&str, Vec<Carried>, Vec<&Policy>, Outcome)> = vec![
            ("no tag", vec![], vec![&mask, &mine], Outcome::Allow),
            (
                "a mask on the column with the tag",
                vec![carried(PII, "low", column("Email"))],
                vec![&mask, &mine],
                with(None, &[("Email", "sha2(`Email`, 256)")]),
            ),
            (
                "one mask on two columns",
                vec![carried(PII, "", column("a")), carried(PII, "", column("b"))],
                vec![&mask],
                with(None, &[("a", "sha2(`a`, 256)"), ("b", "sha2(`b`, 256)")]),
            ),
            (
                "a tag on the table masks no column",
                vec![carried(PII, "high", On::Node(3))],
                vec![&mask, &high],
                Outcome::Allow,
            ),
            (
                "a mask for another value",
                vec![carried(PII, "low", column("a"))],
                vec![&high],
                Outcome::Allow,
            ),
            (
                "two masks on one column",
                vec![carried(PII, "high", column("a"))],
                vec![&high, &mask],
                Outcome::Deny(Refused::TwoMasks {
                    column: "a".to_owned(),
                    policies: vec![mask.id, high.id],
                }),
            ),
            (
                "an inherited filter",
                vec![carried(REGION, "us", On::Node(1))],
                vec![&mine, &ours],
                with(Some("(owner = current_user() or a)"), &[]),
            ),
            (
                "two filters are joined with OR",
                vec![carried(REGION, "eu", On::Node(1))],
                vec![&ours, &mine],
                with(
                    Some("(owner = current_user() or a) OR (array_contains(array('eu'), r))"),
                    &[],
                ),
            ),
            (
                "the nearest value counts, in any order",
                vec![
                    carried(REGION, "us", On::Node(3)),
                    carried(REGION, "eu", On::Node(1)),
                ],
                vec![&ours],
                Outcome::Allow,
            ),
            (
                "a tag on a column filters no row",
                vec![carried(REGION, "eu", column("r"))],
                vec![&ours, &mine],
                Outcome::Allow,
            ),
            (
                "a filter and a mask",
                vec![
                    carried(REGION, "eu", On::Node(3)),
                    carried(PII, "high", column("a")),
                ],
                vec![&ours, &high],
                with(Some("(array_contains(array('eu'), r))"), &[("a", "'***'")]),
            ),
        ];
        for (name, tags, policies, expected) in cases {
            let policies: Vec<Policy> = policies.into_iter().cloned().collect();
            assert_eq!(outcome(&tags, &policies, &[REGION]), expected, "{name}");
            assert_eq!(
                outcome(&tags, &policies, &[PRIVACY]),
                Outcome::Allow,
                "{name}: excepted"
            );
        }
    }

    #[test]
    fn a_stored_expression_that_no_longer_passes_refuses_the_table() {
        let bad = policy(10, REGION, None, Kind::RowFilter, "a) OR (true");
        let tags = [carried(REGION, "", On::Node(0))];
        assert!(matches!(
            outcome(&tags, &[bad], &[]),
            Outcome::Deny(Refused::Expression { policy, .. }) if policy == Uuid::from_u128(10)
        ));
    }
}
