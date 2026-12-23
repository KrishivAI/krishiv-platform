// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a client names on the Iceberg REST surface: the `warehouse` string, the namespace (one level
//! here) and the list pages' tokens.

use uuid::Uuid;

use crate::branches::BranchName;
use crate::iceberg::error::IcebergError;

/// The level separator of a namespace in a path (the specification's default `%1F`).
pub const NAMESPACE_SEPARATOR: char = '\u{1f}';

/// The catalog part of a warehouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRef {
    /// A catalog by name.
    Named(String),
    /// The alias `workspace`: the workspace's default catalog.
    Workspace,
    /// The alias `me`: the `users` catalog, which holds each person's schema.
    Me,
}

/// A parsed `warehouse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warehouse {
    /// `<workspace>/<catalog>`.
    Catalog {
        /// The workspace's name.
        workspace: String,
        /// The catalog.
        catalog: CatalogRef,
    },
    /// `<workspace>@<branch>/<catalog>`: the catalog as a zero-copy branch shows it (`crate::branches`, C2). A
    /// workspace's name holds no `@`, so the first `@` before the `/` starts the branch.
    Branch {
        /// The workspace's name.
        workspace: String,
        /// The branch.
        branch: BranchName,
        /// The catalog.
        catalog: CatalogRef,
    },
    /// `share:<name>` (no share is served in phase 1).
    Share(String),
}

impl Warehouse {
    /// Parses a warehouse. The workspace's name ends at the first `/`; the rest is the catalog's name, any character
    /// allowed. The aliases compare.2's fold, as names do.
    ///
    /// # Errors
    /// [`IcebergError::NoSuchWarehouse`] for a string of neither form: a client cannot name anything by it.
    pub fn parse(warehouse: &str) -> Result<Self, IcebergError> {
        if let Some(share) = warehouse.strip_prefix("share:") {
            return Ok(Self::Share(share.to_owned()));
        }
        let absent = || IcebergError::NoSuchWarehouse(warehouse.to_owned());
        let (workspace, catalog) = warehouse.split_once('/').ok_or_else(absent)?;
        if workspace.is_empty() || catalog.is_empty() {
            return Err(absent());
        }
        let catalog = match crate::names::name_key(catalog).as_str() {
            "workspace" => CatalogRef::Workspace,
            "me" => CatalogRef::Me,
            _ => CatalogRef::Named(catalog.to_owned()),
        };
        if let Some((workspace, branch)) = workspace.split_once('@') {
            if workspace.is_empty() {
                return Err(absent());
            }
            // A name a later release reserved still finds the branch that has it.
            let branch = BranchName::stored(branch).map_err(|_| absent())?;
            return Ok(Self::Branch {
                workspace: workspace.to_owned(),
                branch,
                catalog,
            });
        }
        Ok(Self::Catalog {
            workspace: workspace.to_owned(),
            catalog,
        })
    }
}

/// A warehouse's `prefix`, the first path segment of every call after `getConfig`: the workspace's id and
/// the catalog's, `<workspace id>.<catalog id>` in the hyphenated form. Both are ids, so the prefix survives a
/// rename of either; the workspace's is in it because a catalog's row is read in its workspace's transaction and a
/// personal token reaches every workspace of the organization. A branch's warehouse has the branch's id after a `~`:
/// `<workspace id>.<catalog id>~<branch id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix {
    /// The workspace.
    pub workspace_id: Uuid,
    /// The catalog.
    pub catalog_id: Uuid,
    /// The branch the catalog is seen through; `None` for the catalog itself.
    pub branch_id: Option<Uuid>,
}

impl Prefix {
    /// The prefix's text.
    #[must_use]
    pub fn encode(&self) -> String {
        let catalog = format!("{}.{}", self.workspace_id, self.catalog_id);
        match self.branch_id {
            Some(branch) => format!("{catalog}~{branch}"),
            None => catalog,
        }
    }

    /// Parses a prefix; only the form [`Prefix::encode`] writes is one.
    ///
    /// # Errors
    /// [`IcebergError::NoSuchWarehouse`] for any other text: it names nothing.
    pub fn parse(text: &str) -> Result<Self, IcebergError> {
        let absent = || IcebergError::NoSuchWarehouse(text.to_owned());
        let (workspace, catalog) = text.split_once('.').ok_or_else(absent)?;
        let (catalog, branch) = match catalog.split_once('~') {
            Some((catalog, branch)) => (catalog, Some(branch)),
            None => (catalog, None),
        };
        let prefix = Self {
            workspace_id: Uuid::parse_str(workspace).map_err(|_| absent())?,
            catalog_id: Uuid::parse_str(catalog).map_err(|_| absent())?,
            branch_id: branch
                .map(Uuid::parse_str)
                .transpose()
                .map_err(|_| absent())?,
        };
        if prefix.encode() != text {
            return Err(absent());
        }
        Ok(prefix)
    }
}

/// The one level of a namespace named in a path (already percent-decoded).
///
/// # Errors
/// [`IcebergError::NestedNamespace`] for more than one level; [`IcebergError::BadRequest`] for an empty one.
pub fn namespace_from_path(segment: &str) -> Result<String, IcebergError> {
    let levels: Vec<String> = segment
        .split(NAMESPACE_SEPARATOR)
        .map(str::to_owned)
        .collect();
    namespace_from_levels(&levels)
}

/// The one level of a namespace a path names as one that exists. Namespaces have one level, so a nested one is absent
/// without a look for it. Spark asks for the metadata table `ns.t.snapshots` as the table
/// `snapshots` of the namespace `ns.t`, and falls back to the table `ns.t` only on an absence.
///
/// # Errors
/// [`IcebergError::NoSuchNamespace`] for more than one level; [`IcebergError::BadRequest`] for an empty one.
pub fn existing_namespace(segment: &str) -> Result<String, IcebergError> {
    namespace_from_path(segment).map_err(|e| match e {
        IcebergError::NestedNamespace(name) => IcebergError::NoSuchNamespace(name),
        e => e,
    })
}

/// [`existing_namespace`] of the table `table`: under a nested namespace it is the table that is absent.
///
/// # Errors
/// [`IcebergError::NoSuchTable`] for more than one level; [`IcebergError::BadRequest`] for an empty one.
pub fn namespace_of_table(segment: &str, table: &str) -> Result<String, IcebergError> {
    namespace_from_path(segment).map_err(|e| absent_table(e, table))
}

/// [`namespace_of_table`] for a namespace given as its levels (the source of a rename).
///
/// # Errors
/// [`IcebergError::NoSuchTable`] for more than one level; [`IcebergError::BadRequest`] for none or an empty one.
pub fn levels_of_table(levels: &[String], table: &str) -> Result<String, IcebergError> {
    namespace_from_levels(levels).map_err(|e| absent_table(e, table))
}

fn absent_table(e: IcebergError, table: &str) -> IcebergError {
    match e {
        IcebergError::NestedNamespace(name) => IcebergError::NoSuchTable(format!("{name}.{table}")),
        e => e,
    }
}

/// The one level of a namespace given as its levels (a request body, the `parent` of a list).
///
/// # Errors
/// [`IcebergError::NestedNamespace`] for more than one level; [`IcebergError::BadRequest`] for none or an empty
/// one.
pub fn namespace_from_levels(levels: &[String]) -> Result<String, IcebergError> {
    match levels {
        [] => Err(IcebergError::BadRequest("the namespace is empty".into())),
        [one] if one.is_empty() => Err(IcebergError::BadRequest("the namespace is empty".into())),
        [one] => Ok(one.clone()),
        more => Err(IcebergError::NestedNamespace(more.join("."))),
    }
}

/// The page size when the client names none. Clients that do not follow `next-page-token` still see up to the
/// most a page holds.
pub const DEFAULT_PAGE_SIZE: usize = 1_000;
/// The most a page holds.
pub const MAX_PAGE_SIZE: usize = 1_000;

/// The page size of a list: the client's `pageSize`, at most [`MAX_PAGE_SIZE`].
///
/// # Errors
/// [`IcebergError::BadRequest`] for a size below 1.
pub fn page_size(asked: Option<i64>) -> Result<usize, IcebergError> {
    match asked {
        None => Ok(DEFAULT_PAGE_SIZE),
        Some(n) if n < 1 => Err(IcebergError::BadRequest(format!(
            "pageSize is at least 1; it is {n}"
        ))),
        Some(n) => Ok(usize::try_from(n).map_or(MAX_PAGE_SIZE, |n| n.min(MAX_PAGE_SIZE))),
    }
}

/// A list's position: the last returned row's `name_key`, bound to the list's scope (the catalog for namespaces,
/// the schema for tables) so a token from one list is refused by another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageToken {
    /// The list's scope.
    pub scope: Uuid,
    /// The last returned row's key.
    pub after: String,
}

impl PageToken {
    /// The opaque token: hex of `<scope>` and the key.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut bytes = self.scope.as_bytes().to_vec();
        bytes.extend_from_slice(self.after.as_bytes());
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Reads a token of the list of `scope`.
    ///
    /// # Errors
    /// [`IcebergError::BadRequest`] for a token this server did not make for this list.
    pub fn decode(token: &str, scope: Uuid) -> Result<Self, IcebergError> {
        let refused = || IcebergError::BadRequest("the page token is not one of this list".into());
        // One form per token: lower-case hex digits only (no sign, no upper case).
        if !token.len().is_multiple_of(2)
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(refused());
        }
        let bytes = (0..token.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&token[i..i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| refused())?;
        let (id, key) = bytes.split_at_checked(16).ok_or_else(refused)?;
        let found = Uuid::from_slice(id).map_err(|_| refused())?;
        let after = String::from_utf8(key.to_vec()).map_err(|_| refused())?;
        // A key no row can hold (U+0000 and the rest of `Name::lookup`'s refusals) is no position of this list.
        if found != scope || after.is_empty() || crate::names::Name::lookup(&after).is_none() {
            return Err(refused());
        }
        Ok(Self { scope, after })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_reads_back_only_in_its_own_form() {
        let prefix = Prefix {
            workspace_id: Uuid::new_v4(),
            catalog_id: Uuid::new_v4(),
            branch_id: None,
        };
        let text = prefix.encode();
        assert_eq!(Prefix::parse(&text).ok(), Some(prefix));
        let branch = Prefix {
            branch_id: Some(Uuid::new_v4()),
            ..prefix
        };
        let through = branch.encode();
        assert_eq!(Prefix::parse(&through).ok(), Some(branch));
        assert!(through.starts_with(&format!("{text}~")));
        let simple = format!(
            "{}.{}",
            prefix.workspace_id.simple(),
            prefix.catalog_id.simple()
        );
        for other in [
            simple.as_str(),
            &text.to_uppercase(),
            &prefix.catalog_id.to_string(),
            &format!("{text}."),
            &format!("{text}~"),
            &format!("{through}~"),
            &through.to_uppercase(),
            "",
            ".",
        ] {
            assert!(
                matches!(Prefix::parse(other), Err(IcebergError::NoSuchWarehouse(_))),
                "{other}"
            );
        }
    }

    #[test]
    fn a_warehouse_is_a_workspace_and_a_catalog() -> Result<(), IcebergError> {
        assert_eq!(
            Warehouse::parse("acme/churn_lab")?,
            Warehouse::Catalog {
                workspace: "acme".into(),
                catalog: CatalogRef::Named("churn_lab".into()),
            }
        );
        assert_eq!(
            Warehouse::parse("acme/a/b")?,
            Warehouse::Catalog {
                workspace: "acme".into(),
                catalog: CatalogRef::Named("a/b".into()),
            }
        );
        assert_eq!(Warehouse::parse("share:s")?, Warehouse::Share("s".into()));
        for bad in ["acme", "/acme", "acme/", ""] {
            assert!(
                matches!(Warehouse::parse(bad), Err(IcebergError::NoSuchWarehouse(_))),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_branch_warehouse_names_the_branch_after_the_workspace() -> Result<(), IcebergError> {
        let dev = BranchName::new("dev").map_err(|e| IcebergError::BadRequest(e.to_string()))?;
        assert_eq!(
            Warehouse::parse("acme@dev/workspace")?,
            Warehouse::Branch {
                workspace: "acme".into(),
                branch: dev.clone(),
                catalog: CatalogRef::Workspace,
            }
        );
        // The catalog's part may hold `@`: only the workspace's part is split.
        assert_eq!(
            Warehouse::parse("acme@dev/a@b")?,
            Warehouse::Branch {
                workspace: "acme".into(),
                branch: dev,
                catalog: CatalogRef::Named("a@b".into()),
            }
        );
        assert_eq!(
            Warehouse::parse("acme/a@b")?,
            Warehouse::Catalog {
                workspace: "acme".into(),
                catalog: CatalogRef::Named("a@b".into()),
            }
        );
        for bad in ["@dev/c", "acme@/c", "acme@1x/c", "acme@a@b/c"] {
            assert!(
                matches!(Warehouse::parse(bad), Err(IcebergError::NoSuchWarehouse(_))),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_aliases_fold_as_names_do() -> Result<(), IcebergError> {
        for (text, alias) in [
            ("a/workspace", CatalogRef::Workspace),
            ("a/WORKSPACE", CatalogRef::Workspace),
            ("a/me", CatalogRef::Me),
            ("a/Me", CatalogRef::Me),
        ] {
            assert_eq!(
                Warehouse::parse(text)?,
                Warehouse::Catalog {
                    workspace: "a".into(),
                    catalog: alias,
                },
                "{text}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_namespace_has_one_level() -> Result<(), IcebergError> {
        assert_eq!(namespace_from_path("sales")?, "sales");
        assert!(matches!(
            namespace_from_path("a\u{1f}b"),
            Err(IcebergError::NestedNamespace(n)) if n == "a.b"
        ));
        // Named as something that exists, it is absent; an empty one is still no name.
        assert!(matches!(
            existing_namespace("a\u{1f}b"),
            Err(IcebergError::NoSuchNamespace(n)) if n == "a.b"
        ));
        assert!(matches!(
            namespace_of_table("a\u{1f}b", "t"),
            Err(IcebergError::NoSuchTable(t)) if t == "a.b.t"
        ));
        assert_eq!(existing_namespace("sales")?, "sales");
        assert_eq!(namespace_of_table("sales", "t")?, "sales");
        for empty in [existing_namespace(""), namespace_of_table("", "t")] {
            assert!(matches!(empty, Err(IcebergError::BadRequest(_))));
        }
        assert!(matches!(
            namespace_from_path(""),
            Err(IcebergError::BadRequest(_))
        ));
        assert!(matches!(
            namespace_from_levels(&[]),
            Err(IcebergError::BadRequest(_))
        ));
        assert_eq!(namespace_from_levels(&["x.y".into()])?, "x.y");
        Ok(())
    }

    #[test]
    fn page_sizes_are_capped() -> Result<(), IcebergError> {
        assert_eq!(page_size(None)?, DEFAULT_PAGE_SIZE);
        assert_eq!(page_size(Some(2))?, 2);
        assert_eq!(page_size(Some(5_000))?, MAX_PAGE_SIZE);
        assert!(page_size(Some(0)).is_err());
        assert!(page_size(Some(-1)).is_err());
        Ok(())
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn a_token_is_read_back_only_by_its_own_list() -> Result<(), IcebergError> {
        let scope = Uuid::new_v4();
        let token = PageToken {
            scope,
            after: "sälës".into(),
        };
        assert_eq!(PageToken::decode(&token.encode(), scope)?, token);
        assert!(PageToken::decode(&token.encode(), Uuid::new_v4()).is_err());
        let upper = token.encode().to_uppercase();
        let nul = format!("{}00", hex(scope.as_bytes()));
        let signed = format!("{}+a", hex(scope.as_bytes()));
        for bad in [
            "",
            "zz",
            "abc",
            "00",
            upper.as_str(),
            nul.as_str(),
            signed.as_str(),
        ] {
            assert!(PageToken::decode(bad, scope).is_err(), "{bad}");
        }
        let empty = PageToken {
            scope,
            after: String::new(),
        };
        assert!(PageToken::decode(&empty.encode(), scope).is_err());
        Ok(())
    }
}
