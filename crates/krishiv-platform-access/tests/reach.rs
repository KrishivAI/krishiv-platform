// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The one reach rule ([`a_row_reaches`]) that the decision and the grants listing's "inherited from" rows share
//! (review of `p1/id1-6-decide` finding 3): a row the decision does not count is never listed as inherited.

use krishiv_platform_access::decision::{Kind, Node, Verb, a_row_reaches};

fn node(kind: Kind, id: &str) -> Node {
    Node {
        kind,
        id: id.to_owned(),
        owner: None,
    }
}

#[test]
fn a_use_row_on_the_workspace_reaches_no_node_below() {
    let path = [node(Kind::Workspace, "ws"), node(Kind::Catalog, "c")];
    assert!(!a_row_reaches(&path, 0, 1, Verb::Use));
    assert!(a_row_reaches(&path, 0, 0, Verb::Use));
    assert!(a_row_reaches(&path, 0, 1, Verb::Manage));
}

#[test]
fn a_use_row_on_a_catalog_reaches_its_schema() {
    let path = [
        node(Kind::Workspace, "ws"),
        node(Kind::Catalog, "c"),
        node(Kind::Schema, "s"),
    ];
    assert!(a_row_reaches(&path, 1, 2, Verb::Use));
}

#[test]
fn a_write_row_at_or_above_a_foreign_catalog_does_not_reach_inside_it() {
    let path = [
        node(Kind::Workspace, "ws"),
        node(Kind::ForeignCatalog, "f"),
        node(Kind::Schema, "s"),
        node(Kind::Table, "t"),
    ];
    assert!(!a_row_reaches(&path, 0, 3, Verb::Write));
    assert!(!a_row_reaches(&path, 1, 3, Verb::Write));
    assert!(a_row_reaches(&path, 2, 3, Verb::Write));
    let plain = [
        node(Kind::Workspace, "ws"),
        node(Kind::Catalog, "c"),
        node(Kind::Schema, "s"),
        node(Kind::Table, "t"),
    ];
    assert!(a_row_reaches(&plain, 1, 3, Verb::Write));
}

#[test]
fn no_row_reaches_upward_or_off_the_path() {
    let path = [node(Kind::Workspace, "ws"), node(Kind::Catalog, "c")];
    assert!(!a_row_reaches(&path, 1, 0, Verb::Manage));
    assert!(!a_row_reaches(&path, 0, 5, Verb::Manage));
}
