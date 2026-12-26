// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `Read::children` against `Read::decide` on random trees: the ids and the owner it gives a list's SQL never leave
//! out a child the decision shows, and it asks for every child only when every child is visible.

use krishiv_platform_access::decision::{Kind, Node, Outcome, Role, State, Subject, Verb};
use krishiv_platform_access::read::{Children, HeldGrant, Read, Stamp};
use proptest::prelude::*;
use uuid::Uuid;

const WORKSPACE: Uuid = Uuid::from_u128(100);
const P: Uuid = Uuid::from_u128(1);
const T1: Uuid = Uuid::from_u128(2);
const T2: Uuid = Uuid::from_u128(3);
const OTHER: Uuid = Uuid::from_u128(4);
const TAG: Uuid = Uuid::from_u128(5);

/// The kinds a list pages through under a schema.
const LEAVES: [Kind; 8] = [
    Kind::Table,
    Kind::View,
    Kind::MaterializedView,
    Kind::StreamingTable,
    Kind::Volume,
    Kind::Function,
    Kind::Secret,
    Kind::MetricView,
];

/// The nodes above, and children of one kind: each has an id and an owner.
#[derive(Debug, Clone)]
struct Tree {
    parent: Vec<Node>,
    children: Vec<Node>,
}

fn arb_owner() -> impl Strategy<Value = Option<Uuid>> {
    prop_oneof![
        6 => Just(Some(OTHER)),
        1 => Just(Some(P)),
        1 => Just(Some(T1)),
        1 => Just(None),
    ]
}

fn arb_tree() -> impl Strategy<Value = Tree> {
    (
        prop::bool::ANY,
        1usize..=3,
        prop::sample::select(LEAVES.to_vec()),
        prop::collection::vec(arb_owner(), 7),
    )
        .prop_map(|(foreign, depth, leaf, owners)| {
            let catalog = if foreign {
                Kind::ForeignCatalog
            } else {
                Kind::Catalog
            };
            let kinds = [Kind::Workspace, catalog, Kind::Schema, leaf];
            let parent = (0..depth)
                .map(|i| Node {
                    kind: kinds[i],
                    id: if i == 0 {
                        WORKSPACE.to_string()
                    } else {
                        format!("above{i}")
                    },
                    owner: if i == 0 { None } else { owners[i] },
                })
                .collect();
            let children = (0..4)
                .map(|i| Node {
                    kind: kinds[depth],
                    id: format!("child{i}"),
                    owner: owners[3 + i],
                })
                .collect();
            Tree { parent, children }
        })
}

fn every_verb() -> Vec<Verb> {
    let mut verbs = vec![
        Verb::Use,
        Verb::Read,
        Verb::Write,
        Verb::Run,
        Verb::RunCode,
        Verb::Manage,
    ];
    verbs.extend(Kind::ALL.map(Verb::Create));
    verbs
}

/// Rows on any node of the tree, `USE` more often than the rest so that the children are reached.
fn arb_rows(tree: &Tree) -> impl Strategy<Value = Vec<HeldGrant>> + use<> {
    let nodes: Vec<(Kind, String)> = tree
        .parent
        .iter()
        .chain(&tree.children)
        .map(|node| (node.kind, node.id.clone()))
        .collect();
    let verb = prop_oneof![
        2 => Just(Verb::Use),
        3 => prop::sample::select(every_verb()),
    ];
    let row = (
        prop::sample::select(nodes),
        verb,
        prop::sample::select(vec![P, T1, T2, OTHER]),
        prop_oneof![3 => Just(None), 1 => Just(Some(TAG))],
    )
        .prop_map(|((kind, id), verb, grantee, tag)| HeldGrant {
            kind,
            id,
            verb,
            grantee,
            expires_at: None,
            tag,
        });
    prop::collection::vec(row, 0..10)
}

fn arb_subject() -> impl Strategy<Value = Subject> {
    let state = prop_oneof![
        12 => Just(State::Active),
        1 => Just(State::Pending),
        1 => Just(State::Deactivated),
        1 => Just(State::Absent),
    ];
    let role = (
        prop::sample::select(vec![Role::Viewer, Role::Operator, Role::Admin]),
        prop::sample::select(vec![P, T1]),
    );
    (
        state,
        prop::bool::ANY,
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.8),
        prop::collection::vec(role, 0..3),
        0..3u8,
    )
        .prop_map(|(state, in_team, org_admin, member, roles, kind)| {
            let teams = if in_team { vec![T1] } else { Vec::new() };
            Subject {
                id: P,
                state,
                // The store reads only roles bound to the principal or one of its teams.
                roles: roles
                    .into_iter()
                    .filter(|(_, holder)| *holder == P || teams.contains(holder))
                    .collect(),
                teams,
                org_admin,
                member,
                own_member: member,
                agent: kind == 0,
                person: kind == 1,
            }
        })
}

fn read(subject: Subject, live: bool, rows: Vec<HeldGrant>) -> Read {
    Read {
        // The store reads only rows of the principal and its teams.
        rows: rows
            .into_iter()
            .filter(|row| row.grantee == P || subject.teams.contains(&row.grantee))
            .collect(),
        subject,
        live,
        holds_for: None,
        stamp: Stamp {
            permissions: 0,
            principal: 0,
            principal_version: 0,
        },
    }
}

fn visible(read: &Read, parent: &[Node], child: &Node) -> bool {
    let path: Vec<Node> = parent.iter().chain([child]).cloned().collect();
    matches!(
        read.decide(WORKSPACE, &path, Verb::Use).outcome,
        Outcome::Allowed | Outcome::Denied
    )
}

/// What a list's SQL reads with this filter.
fn reads(filter: &Children, child: &Node) -> bool {
    match filter {
        Children::All => true,
        Children::Only { ids, owner } => {
            ids.contains(&child.id) || (owner.is_some() && child.owner == *owner)
        }
        Children::None => false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn no_visible_child_is_left_out(
        (tree, rows) in arb_tree().prop_flat_map(|tree| {
            let rows = arb_rows(&tree);
            (Just(tree), rows)
        }),
        subject in arb_subject(),
        live in prop::bool::weighted(0.95),
    ) {
        let read = read(subject, live, rows);
        let kind = tree.children[0].kind;
        let filter = read.children(WORKSPACE, &tree.parent, kind);
        for child in &tree.children {
            let seen = visible(&read, &tree.parent, child);
            prop_assert!(!seen || reads(&filter, child), "{child:?} is left out of {filter:?}");
            prop_assert!(seen || filter != Children::All, "{child:?} is hidden and every child is read");
        }
    }
}

fn node(kind: Kind, id: &str) -> Node {
    Node {
        kind,
        id: id.to_owned(),
        owner: Some(OTHER),
    }
}

fn schema() -> [Node; 3] {
    [
        Node {
            kind: Kind::Workspace,
            id: WORKSPACE.to_string(),
            owner: None,
        },
        node(Kind::Catalog, "c"),
        node(Kind::Schema, "s"),
    ]
}

fn member(roles: Vec<(Role, Uuid)>) -> Subject {
    Subject {
        id: P,
        state: State::Active,
        teams: vec![T1],
        org_admin: false,
        member: true,
        own_member: true,
        roles,
        agent: false,
        person: true,
    }
}

fn row(kind: Kind, id: &str, verb: Verb, grantee: Uuid, tag: Option<Uuid>) -> HeldGrant {
    HeldGrant {
        kind,
        id: id.to_owned(),
        verb,
        grantee,
        expires_at: None,
        tag,
    }
}

#[test]
fn a_flowing_right_reads_every_child_and_a_row_on_a_child_reads_that_one() {
    let use_above = [
        row(Kind::Catalog, "c", Verb::Use, P, None),
        row(Kind::Schema, "s", Verb::Use, P, None),
    ];
    let with = |more: &[HeldGrant]| {
        let rows = use_above.iter().chain(more).cloned().collect();
        read(member(Vec::new()), true, rows).children(WORKSPACE, &schema(), Kind::Table)
    };

    // `USE` on the schema shows no table: only rows on the tables count, each id once, a view's row not.
    assert_eq!(
        with(&[
            row(Kind::Table, "t2", Verb::Read, T1, Some(TAG)),
            row(Kind::Table, "t1", Verb::Read, P, None),
            row(Kind::Table, "t1", Verb::Write, T1, None),
            row(Kind::View, "v1", Verb::Read, P, None),
        ]),
        Children::Only {
            ids: vec!["t1".to_owned(), "t2".to_owned()],
            owner: Some(P),
        }
    );
    assert_eq!(
        with(&[]),
        Children::Only {
            ids: Vec::new(),
            owner: Some(P),
        }
    );
    // An agent sees nothing for owning it, so what it owns is not read.
    let agent = Subject {
        agent: true,
        person: false,
        ..member(Vec::new())
    };
    assert_eq!(
        read(agent, true, use_above.to_vec()).children(WORKSPACE, &schema(), Kind::Table),
        Children::Only {
            ids: Vec::new(),
            owner: None,
        }
    );
    // `READ` on the schema flows to every table.
    assert_eq!(
        with(&[row(Kind::Schema, "s", Verb::Read, T1, None)]),
        Children::All
    );
}

#[test]
fn an_admin_reads_every_child_and_nobody_reads_below_a_missing_use() {
    let admin = read(member(vec![(Role::Admin, P)]), true, Vec::new());
    assert_eq!(
        admin.children(WORKSPACE, &schema(), Kind::Table),
        Children::All
    );

    // `USE` on the schema alone: the catalog above it is not held (a row flows down, never up), so nothing shows.
    let rows = vec![
        row(Kind::Schema, "s", Verb::Use, P, None),
        row(Kind::Table, "t1", Verb::Read, P, None),
    ];
    let below = read(member(Vec::new()), true, rows.clone());
    assert_eq!(
        below.children(WORKSPACE, &schema(), Kind::Table),
        Children::None
    );

    // Another workspace's read, a deleted workspace and a deactivated principal show nothing either.
    assert_eq!(
        admin.children(OTHER, &schema(), Kind::Table),
        Children::None
    );
    let deleted = read(member(vec![(Role::Admin, P)]), false, Vec::new());
    assert_eq!(
        deleted.children(WORKSPACE, &schema(), Kind::Table),
        Children::None
    );
    let mut subject = member(vec![(Role::Admin, P)]);
    subject.state = State::Deactivated;
    assert_eq!(
        read(subject, true, rows).children(WORKSPACE, &schema(), Kind::Table),
        Children::None
    );
}
