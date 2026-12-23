// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a page of a result starts, and the session's position for a request's catalog and schema.

/// Where a page starts: after the response `after` (`None`: the first), `skip` rows into the next batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PageCursor {
    pub(super) after: Option<String>,
    pub(super) skip: usize,
}

impl PageCursor {
    /// `None` for a token this engine never gave.
    pub(super) fn parse(token: &str) -> Option<Self> {
        let (skip, after) = token.split_once('.')?;
        if skip.is_empty() || !skip.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            after: (!after.is_empty()).then(|| after.to_owned()),
            skip: skip.parse().ok()?,
        })
    }

    pub(super) fn token(&self) -> String {
        format!(
            "{}.{}",
            self.skip,
            self.after.as_deref().unwrap_or_default()
        )
    }
}

/// What sets the session's position for a request's catalog and schema.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Position {
    /// SQL: both names, or a schema alone with the keyword (a bare `USE x` takes a catalog named `x` first).
    Sql(String),
    /// A catalog alone: the catalog call, which never sets a namespace.
    Catalog(String),
}

pub(super) fn position(catalog: Option<&str>, schema: Option<&str>) -> Option<Position> {
    let quote = |s: &str| format!("`{}`", s.replace('`', "``"));
    match (catalog, schema) {
        (Some(c), Some(s)) => Some(Position::Sql(format!("USE {}.{}", quote(c), quote(s)))),
        (None, Some(s)) => Some(Position::Sql(format!("USE SCHEMA {}", quote(s)))),
        (Some(c), None) => Some(Position::Catalog(c.to_owned())),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{PageCursor, Position, position};

    #[test]
    fn a_cursor_reads_back_and_a_foreign_one_is_refused() {
        let c = PageCursor {
            after: Some("r.7".to_owned()),
            skip: 12,
        };
        assert_eq!(PageCursor::parse(&c.token()), Some(c));
        assert_eq!(
            PageCursor::parse("0."),
            Some(PageCursor {
                after: None,
                skip: 0
            })
        );
        for bad in ["", ".r1", "x.r1", "r1", "-1.r1"] {
            assert_eq!(PageCursor::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_position_quotes_names_and_never_reads_one_as_the_other() {
        let sql = |s: &str| Some(Position::Sql(s.to_owned()));
        assert_eq!(
            position(Some("main"), Some("sales")),
            sql("USE `main`.`sales`")
        );
        assert_eq!(position(None, Some("a`b")), sql("USE SCHEMA `a``b`"));
        assert_eq!(
            position(Some("c"), None),
            Some(Position::Catalog("c".to_owned()))
        );
        assert_eq!(position(None, None), None);
    }
}
