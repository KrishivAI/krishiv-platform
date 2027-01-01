// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The decision against a slow reference on random trees, and the cases the spec names: the chain of the "why
//! can't I?" example, the two exceptions to `MANAGE`, the organization admin's lack of data rights, a
//! principal that is not active, hidden against denied, and what an agent never holds.
//!
//! The reference is written from the rule's text again, as sets: for each node and each verb it asks "does any
//! source give it?" by scanning every row, role and owner, with its own tables of each kind's verbs and each
//! role's rights; it never builds a chain. The decision's chain is checked link by link against the inputs.

use krishiv_platform_access::decision::{
    Decision, GrantRow, How, Kind, Link, Node, Outcome, Role, State, Subject, Verb, decide,
    folder_nodes,
};
use proptest::prelude::*;
use uuid::Uuid;

const P: Uuid = Uuid::from_u128(1);
const T1: Uuid = Uuid::from_u128(2);
const T2: Uuid = Uuid::from_u128(3);
const OTHER: Uuid = Uuid::from_u128(4);
/// A governed tag on a node of the path.
const TAG: Uuid = Uuid::from_u128(5);

// ---------------------------------------------------------------------------------------------------------------
// The reference.

/// Access model section 4a, written as lists (the decision uses `Kind::takes`).
fn verbs_of(kind: Kind) -> &'static [Verb] {
    use Verb::{Read, Run, Use, Write};
    match kind {
        Kind::Workspace
        | Kind::Catalog
        | Kind::ForeignCatalog
        | Kind::Schema
        | Kind::Connection
        | Kind::StorageCredential
        | Kind::ExternalLocation => &[Use],
        Kind::Tag => &[Use, Write],
        Kind::Table | Kind::StreamingTable | Kind::Volume | Kind::VolumePath | Kind::Alert => {
            &[Read, Write]
        }
        Kind::View | Kind::MetricView | Kind::Secret | Kind::Deployment => &[Read],
        Kind::MaterializedView | Kind::App => &[Read, Run],
        Kind::Function | Kind::Compute => &[Run],
        Kind::Job | Kind::Pipeline => &[Read, Write, Run],
        Kind::Project => &[],
        Kind::Branch | Kind::SavedQuery | Kind::Dashboard => &[],
    }
}

/// The nodes above the object that are entered with `USE`: a volume and its folders are not.
fn entered(path: &[Node]) -> Vec<usize> {
    (0..path.len().saturating_sub(1))
        .filter(|a| !matches!(path[*a].kind, Kind::Volume | Kind::VolumePath))
        .collect()
}

/// Access model section 5, written as (verb, kind) pairs; the admin is `MANAGE` everywhere.
fn role_rights(role: Role) -> Vec<(Verb, Kind)> {
    let viewer = vec![
        (Verb::Use, Kind::Workspace),
        (Verb::Use, Kind::Catalog),
        (Verb::Run, Kind::Compute),
    ];
    match role {
        Role::Viewer => viewer,
        Role::Operator => {
            let mut rights = viewer;
            rights.extend([
                (Verb::Create(Kind::Catalog), Kind::Workspace),
                (Verb::Create(Kind::Compute), Kind::Workspace),
                (Verb::Create(Kind::Job), Kind::Workspace),
                (Verb::Create(Kind::Branch), Kind::Workspace),
                (Verb::Create(Kind::SavedQuery), Kind::Workspace),
                (Verb::Create(Kind::Dashboard), Kind::Workspace),
                (Verb::Run, Kind::Job),
            ]);
            rights
        }
        Role::Admin => Kind::ALL.iter().map(|kind| (Verb::Manage, *kind)).collect(),
    }
}

fn in_foreign(path: &[Node], d: usize) -> bool {
    path[..=d].iter().any(|n| n.kind == Kind::ForeignCatalog)
}

fn manage_covers(path: &[Node], v: Verb, d: usize) -> bool {
    v != Verb::RunCode && !(v == Verb::Write && in_foreign(path, d))
}

fn is_holder(s: &Subject, who: Uuid) -> bool {
    who == s.id || s.teams.contains(&who)
}

/// Rule 8: an agent holds no `MANAGE`, no `WRITE`, no `CREATE` and no `READ` of a secret, and of everything else only
/// what its own rows (of the other verbs), its own `viewer` role and its own membership give: the reference of a person
/// given only those sources, on the path with no owner.
fn ref_holds(s: &Subject, path: &[Node], rows: &[GrantRow], v: Verb, d: usize) -> bool {
    if !s.agent {
        return ref_holds_any(s, path, rows, v, d);
    }
    if matches!(v, Verb::Manage | Verb::Write | Verb::Create(_))
        || (v == Verb::Read && path[d].kind == Kind::Secret)
    {
        return false;
    }
    let own = Subject {
        teams: Vec::new(),
        org_admin: false,
        // Its own membership only, as a team gives it nothing.
        member: s.own_member,
        roles: s
            .roles
            .iter()
            .copied()
            .filter(|r| *r == (Role::Viewer, s.id))
            .collect(),
        agent: false,
        ..s.clone()
    };
    let rows: Vec<GrantRow> = rows
        .iter()
        .copied()
        .filter(|r| {
            r.grantee == s.id && !matches!(r.verb, Verb::Manage | Verb::Write | Verb::Create(_))
        })
        .collect();
    let path: Vec<Node> = path
        .iter()
        .map(|n| Node {
            owner: None,
            ..n.clone()
        })
        .collect();
    ref_holds_any(&own, &path, &rows, v, d)
}

fn ref_holds_any(s: &Subject, path: &[Node], rows: &[GrantRow], v: Verb, d: usize) -> bool {
    for r in rows {
        if !is_holder(s, r.grantee) || r.at > d {
            continue;
        }
        // A tag gives `READ` and nothing else (design/platform-id2-governed-tags.md section 5).
        if r.tag.is_some() && r.verb != Verb::Read {
            continue;
        }
        let gives = r.verb == v || (r.verb == Verb::Manage && manage_covers(path, v, d));
        if !gives {
            continue;
        }
        if r.at < d {
            if matches!(r.verb, Verb::Create(_) | Verb::RunCode) {
                continue;
            }
            if r.verb == Verb::Use && path[r.at].kind == Kind::Workspace {
                continue;
            }
            if r.verb != Verb::Manage && !verbs_of(path[d].kind).contains(&r.verb) {
                continue;
            }
        }
        if r.verb == Verb::RunCode && (r.grantee != s.id || path[r.at].kind != Kind::Workspace) {
            continue;
        }
        if r.verb == Verb::Write && in_foreign(path, d) {
            let foreign = path
                .iter()
                .position(|n| n.kind == Kind::ForeignCatalog)
                .unwrap_or(usize::MAX);
            if r.at <= foreign && d > foreign {
                continue;
            }
        }
        return true;
    }
    for (role, _) in &s.roles {
        for (rv, kind) in role_rights(*role) {
            if kind != path[d].kind {
                continue;
            }
            if rv == v || (rv == Verb::Manage && manage_covers(path, v, d)) {
                return true;
            }
        }
    }
    if s.member && v == Verb::Use && d == 0 {
        return true;
    }
    if manage_covers(path, v, d) && path[..=d].iter().any(|n| n.owner == Some(s.id)) {
        return true;
    }
    s.org_admin && matches!(v, Verb::Use | Verb::Manage)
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
    verbs.extend(Kind::ALL.iter().map(|k| Verb::Create(*k)));
    verbs
}

/// Rule 3: a person's own role counts only while it is a member itself.
fn effective(s: &Subject) -> Subject {
    let mut s = s.clone();
    if s.person && !s.own_member {
        let id = s.id;
        s.roles.retain(|r| r.1 != id);
    }
    s
}

fn reference(s: &Subject, path: &[Node], rows: &[GrantRow], v: Verb) -> Outcome {
    let s = &effective(s);
    if s.state != State::Active {
        return Outcome::Inactive(s.state);
    }
    let Some(last) = path.len().checked_sub(1) else {
        return Outcome::Hidden;
    };
    let above = entered(path)
        .into_iter()
        .all(|a| ref_holds(s, path, rows, Verb::Use, a));
    if above && ref_holds(s, path, rows, v, last) {
        Outcome::Allowed
    } else if above
        && every_verb()
            .into_iter()
            .any(|u| ref_holds(s, path, rows, u, last))
    {
        Outcome::Denied
    } else {
        Outcome::Hidden
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Checking a chain against the inputs.

/// Whether `link` (not missing) is a true statement about the inputs.
fn link_is_true(s: &Subject, path: &[Node], rows: &[GrantRow], link: &Link) -> bool {
    let row_of = |who: Uuid, tag: Option<Uuid>| {
        rows.iter()
            .any(|r| r.at == link.at && r.verb == link.verb && r.grantee == who && r.tag == tag)
    };
    let named_row = |who: Uuid| row_of(who, None);
    let source_ok = match link.how {
        How::Direct => named_row(s.id),
        How::Team(team) => s.teams.contains(&team) && named_row(team),
        How::Tag { tag, team } => {
            link.verb == Verb::Read
                && team.is_none_or(|t| s.teams.contains(&t))
                && row_of(team.unwrap_or(s.id), Some(tag))
        }
        How::Role(role, holder) => {
            s.roles.contains(&(role, holder.unwrap_or(s.id)))
                && role_rights(role).contains(&(link.verb, path[link.on].kind))
        }
        How::Owner => path[link.at].owner == Some(s.id) && link.verb == Verb::Manage,
        How::OrganizationAdmin => s.org_admin && matches!(link.verb, Verb::Use | Verb::Manage),
        How::Member => {
            (if s.agent { s.own_member } else { s.member })
                && link.on == 0
                && link.at == 0
                && link.verb == Verb::Use
        }
        How::Missing => false,
    };
    // Rule 8: an agent's link names its own row, its own `viewer` role or membership, never `MANAGE`.
    let agent_ok = !s.agent
        || (link.verb != Verb::Manage
            && matches!(
                link.how,
                How::Direct
                    | How::Tag { team: None, .. }
                    | How::Role(Role::Viewer, None)
                    | How::Member
            ));
    // The link's verb is held on `on` by the reference too (so the named source really reaches it).
    source_ok && agent_ok && link.at <= link.on && ref_holds(s, path, rows, link.verb, link.on)
}

fn check_chain(s: &Subject, path: &[Node], rows: &[GrantRow], v: Verb, d: &Decision) {
    let s = &effective(s);
    match d.outcome {
        Outcome::Inactive(_) => assert!(d.chain.is_empty()),
        Outcome::Allowed => {
            let mut on = entered(path);
            on.push(path.len() - 1);
            assert_eq!(d.chain.len(), on.len(), "{d:?}");
            for (link, i) in d.chain.iter().zip(on) {
                assert_eq!(link.on, i);
                let wanted = if i + 1 == path.len() { v } else { Verb::Use };
                assert!(
                    link.verb == wanted
                        || (link.verb == Verb::Manage && manage_covers(path, wanted, i)),
                    "link {i} names {:?} for {wanted:?}",
                    link.verb
                );
                assert!(link_is_true(s, path, rows, link), "false link {link:?}");
            }
        }
        Outcome::Denied | Outcome::Hidden => {
            assert!(!d.chain.is_empty(), "a refusal names its missing link");
            let Some((last, before)) = d.chain.split_last() else {
                return;
            };
            assert_eq!(last.how, How::Missing);
            for (link, i) in before.iter().zip(entered(path)) {
                assert_eq!(link.on, i);
                assert!(link_is_true(s, path, rows, link), "false link {link:?}");
            }
            if last.on + 1 < path.len() {
                assert_eq!(last.verb, Verb::Use);
                assert!(!ref_holds(s, path, rows, Verb::Use, last.on));
            } else {
                assert_eq!(last.verb, v);
                assert!(!ref_holds(s, path, rows, v, last.on));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Random trees.

const DATA_LEAVES: [Kind; 8] = [
    Kind::Table,
    Kind::View,
    Kind::MaterializedView,
    Kind::StreamingTable,
    Kind::Volume,
    Kind::Function,
    Kind::Secret,
    Kind::MetricView,
];
const RESOURCES: [Kind; 11] = [
    Kind::Compute,
    Kind::Job,
    Kind::Pipeline,
    Kind::App,
    Kind::Project,
    Kind::Alert,
    Kind::Deployment,
    Kind::Connection,
    Kind::StorageCredential,
    Kind::ExternalLocation,
    Kind::Catalog,
];

fn arb_path() -> impl Strategy<Value = Vec<Node>> {
    let owner = prop_oneof![Just(None), Just(Some(P)), Just(Some(OTHER)), Just(Some(T1))];
    let data = (
        prop::bool::ANY,
        prop::sample::select(DATA_LEAVES.to_vec()),
        1usize..=4,
    )
        .prop_map(|(foreign, leaf, len)| {
            let catalog = if foreign {
                Kind::ForeignCatalog
            } else {
                Kind::Catalog
            };
            let mut kinds = vec![Kind::Workspace, catalog, Kind::Schema, leaf];
            kinds.truncate(len);
            kinds
        });
    let resource = prop::sample::select(RESOURCES.to_vec()).prop_map(|k| vec![Kind::Workspace, k]);
    let folders = (1usize..=3).prop_map(|depth| {
        let mut kinds = vec![Kind::Workspace, Kind::Catalog, Kind::Schema, Kind::Volume];
        kinds.extend(std::iter::repeat_n(Kind::VolumePath, depth));
        kinds
    });
    prop_oneof![data, resource, folders]
        .prop_flat_map(move |kinds| {
            let n = kinds.len();
            (Just(kinds), prop::collection::vec(owner.clone(), n))
        })
        .prop_map(|(kinds, owners)| {
            kinds
                .into_iter()
                .zip(owners)
                .enumerate()
                .map(|(i, (kind, owner))| Node {
                    kind,
                    id: format!("n{i}"),
                    owner,
                })
                .collect()
        })
}

fn arb_verb() -> impl Strategy<Value = Verb> {
    prop::sample::select(every_verb())
}

fn arb_rows(len: usize) -> impl Strategy<Value = Vec<GrantRow>> {
    let row = (
        0..len,
        arb_verb(),
        prop::sample::select(vec![P, T1, T2, OTHER]),
        prop_oneof![3 => Just(None), 1 => Just(Some(TAG))],
    )
        .prop_map(|(at, verb, grantee, tag)| GrantRow {
            at,
            verb,
            grantee,
            expires_at: None,
            tag,
        });
    prop::collection::vec(row, 0..10)
}

fn arb_subject() -> impl Strategy<Value = Subject> {
    let state = prop_oneof![
        8 => Just(State::Active),
        1 => Just(State::Pending),
        1 => Just(State::Deactivated),
        1 => Just(State::Absent),
    ];
    let roles = prop::collection::vec(
        (
            prop::sample::select(vec![Role::Viewer, Role::Operator, Role::Admin]),
            prop::sample::select(vec![P, T1, T2]),
        ),
        0..3,
    );
    (
        state,
        prop::bool::ANY,
        prop::bool::ANY,
        prop::bool::weighted(0.15),
        // Not a member, a member through a team only, a member itself.
        0..3u8,
        roles,
        prop::bool::weighted(0.25),
        prop::bool::ANY,
    )
        .prop_map(
            |(state, in_t1, in_t2, org_admin, member, roles, agent, person)| {
                let mut teams = Vec::new();
                if in_t1 {
                    teams.push(T1);
                }
                if in_t2 {
                    teams.push(T2);
                }
                // The store reads only roles bound to the principal or one of its teams.
                let roles = roles
                    .into_iter()
                    .filter(|(_, holder)| *holder == P || teams.contains(holder))
                    .collect();
                Subject {
                    id: P,
                    state,
                    teams,
                    org_admin,
                    member: member > 0,
                    own_member: member > 1,
                    roles,
                    agent,
                    // A kind: never both.
                    person: person && !agent,
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn the_decision_equals_the_reference(
        (path, rows) in arb_path().prop_flat_map(|path| { let n = path.len(); (Just(path), arb_rows(n)) }),
        subject in arb_subject(),
        verb in arb_verb(),
    ) {
        let decision = decide(&subject, &path, &rows, verb);
        prop_assert_eq!(decision.outcome, reference(&subject, &path, &rows, verb));
        check_chain(&subject, &path, &rows, verb, &decision);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The named cases.

fn subject() -> Subject {
    Subject {
        id: P,
        state: State::Active,
        teams: vec![T1],
        org_admin: false,
        member: true,
        own_member: true,
        roles: Vec::new(),
        agent: false,
        person: false,
    }
}

fn node(kind: Kind, id: &str) -> Node {
    Node {
        kind,
        id: id.to_owned(),
        owner: None,
    }
}

fn data_path(catalog: Kind) -> Vec<Node> {
    vec![
        node(Kind::Workspace, "acme"),
        node(catalog, "acme"),
        node(Kind::Schema, "acme.sales"),
        node(Kind::Table, "acme.sales.orders"),
    ]
}

#[test]
fn a_viewer_without_use_on_the_schema_is_told_which_use_is_missing() {
    // Access model section 7's example: USE on the workspace and the catalog by the viewer role, no grant on
    // the schema, so the table is hidden and the chain ends at the schema.
    let mut s = subject();
    s.roles = vec![(Role::Viewer, P)];
    let path = data_path(Kind::Catalog);
    let rows = [GrantRow {
        at: 3,
        verb: Verb::Read,
        grantee: P,
        expires_at: None,
        tag: None,
    }];
    let d = decide(&s, &path, &rows, Verb::Read);
    assert_eq!(d.outcome, Outcome::Hidden);
    assert_eq!(
        d.chain,
        vec![
            Link {
                on: 0,
                verb: Verb::Use,
                at: 0,
                how: How::Role(Role::Viewer, None),
                expires_at: None,
            },
            Link {
                on: 1,
                verb: Verb::Use,
                at: 0,
                how: How::Role(Role::Viewer, None),
                expires_at: None,
            },
            Link {
                on: 2,
                verb: Verb::Use,
                at: 2,
                how: How::Missing,
                expires_at: None,
            },
        ]
    );
    // A USE on the schema through a team opens it; the READ row on the table is the principal's.
    let rows = [
        rows[0],
        GrantRow {
            at: 2,
            verb: Verb::Use,
            grantee: T1,
            expires_at: None,
            tag: None,
        },
    ];
    let d = decide(&s, &path, &rows, Verb::Read);
    assert_eq!(d.outcome, Outcome::Allowed);
    assert_eq!(d.chain[2].how, How::Team(T1));
    assert_eq!(
        d.chain[3],
        Link {
            on: 3,
            verb: Verb::Read,
            at: 3,
            how: How::Direct,
            expires_at: None,
        }
    );
    // WRITE was not granted: visible, so 403, not 404.
    assert_eq!(
        decide(&s, &path, &rows, Verb::Write).outcome,
        Outcome::Denied
    );
}

#[test]
fn manage_does_not_give_write_in_a_foreign_catalog() {
    let mut s = subject();
    s.roles = vec![(Role::Admin, P)];
    let path = data_path(Kind::ForeignCatalog);
    assert_eq!(decide(&s, &path, &[], Verb::Read).outcome, Outcome::Allowed);
    let d = decide(&s, &path, &[], Verb::Write);
    assert_eq!(d.outcome, Outcome::Denied);
    assert_eq!(d.chain.last().map(|l| l.how), Some(How::Missing));
    // Nor a WRITE granted on the foreign catalog itself, nor ownership of the table.
    let mut owned = path.clone();
    owned[3].owner = Some(P);
    let on_catalog = [GrantRow {
        at: 1,
        verb: Verb::Write,
        grantee: P,
        expires_at: None,
        tag: None,
    }];
    assert_eq!(
        decide(&s, &owned, &on_catalog, Verb::Write).outcome,
        Outcome::Denied
    );
    // A WRITE by name on the schema reaches its table.
    let on_schema = [GrantRow {
        at: 2,
        verb: Verb::Write,
        grantee: T1,
        expires_at: None,
        tag: None,
    }];
    let d = decide(&s, &path, &on_schema, Verb::Write);
    assert_eq!(d.outcome, Outcome::Allowed);
    assert_eq!(
        d.chain[3],
        Link {
            on: 3,
            verb: Verb::Write,
            at: 2,
            how: How::Team(T1),
            expires_at: None,
        }
    );
    // In a catalog that is not foreign the admin's MANAGE covers WRITE.
    assert_eq!(
        decide(&s, &data_path(Kind::Catalog), &[], Verb::Write).outcome,
        Outcome::Allowed
    );
}

#[test]
fn run_code_is_granted_by_name_only() {
    let mut s = subject();
    s.roles = vec![(Role::Admin, P)];
    let ws = vec![node(Kind::Workspace, "acme")];
    assert_eq!(decide(&s, &ws, &[], Verb::RunCode).outcome, Outcome::Denied);
    let by_team = [GrantRow {
        at: 0,
        verb: Verb::RunCode,
        grantee: T1,
        expires_at: None,
        tag: None,
    }];
    assert_eq!(
        decide(&s, &ws, &by_team, Verb::RunCode).outcome,
        Outcome::Denied
    );
    let by_name = [GrantRow {
        at: 0,
        verb: Verb::RunCode,
        grantee: P,
        expires_at: None,
        tag: None,
    }];
    let d = decide(&s, &ws, &by_name, Verb::RunCode);
    assert_eq!(d.outcome, Outcome::Allowed);
    assert_eq!(
        d.chain,
        vec![Link {
            on: 0,
            verb: Verb::RunCode,
            at: 0,
            how: How::Direct,
            expires_at: None,
        }]
    );
}

#[test]
fn the_organization_admin_manages_and_reads_nothing() {
    let mut s = subject();
    s.member = false;
    s.own_member = false;
    s.org_admin = true;
    let path = data_path(Kind::Catalog);
    let d = decide(&s, &path, &[], Verb::Manage);
    assert_eq!(d.outcome, Outcome::Allowed);
    assert!(d.chain.iter().all(|l| l.how == How::OrganizationAdmin));
    for verb in [Verb::Read, Verb::Write, Verb::Create(Kind::Table)] {
        assert_eq!(
            decide(&s, &path, &[], verb).outcome,
            Outcome::Denied,
            "{verb:?}"
        );
    }
}

#[test]
fn an_owner_manages_below_and_a_principal_not_active_holds_nothing() {
    let mut s = subject();
    s.roles = vec![(Role::Viewer, T1)];
    let mut path = data_path(Kind::Catalog);
    path[2].owner = Some(P);
    let d = decide(&s, &path, &[], Verb::Write);
    assert_eq!(d.outcome, Outcome::Allowed);
    assert_eq!(d.chain[1].how, How::Role(Role::Viewer, Some(T1)));
    assert_eq!(
        d.chain[2],
        Link {
            on: 2,
            verb: Verb::Manage,
            at: 2,
            how: How::Owner,
            expires_at: None,
        }
    );
    assert_eq!(
        d.chain[3],
        Link {
            on: 3,
            verb: Verb::Manage,
            at: 2,
            how: How::Owner,
            expires_at: None,
        }
    );
    for state in [State::Pending, State::Deactivated, State::Absent] {
        s.state = state;
        let d = decide(&s, &path, &[], Verb::Use);
        assert_eq!(
            d,
            Decision {
                outcome: Outcome::Inactive(state),
                chain: Vec::new()
            }
        );
    }
}

#[test]
fn use_on_the_workspace_is_membership_and_does_not_flow() {
    let s = subject();
    let path = data_path(Kind::Catalog);
    let rows = [GrantRow {
        at: 0,
        verb: Verb::Use,
        grantee: P,
        expires_at: None,
        tag: None,
    }];
    assert_eq!(
        decide(&s, &path[..1], &rows, Verb::Use).outcome,
        Outcome::Allowed
    );
    assert_eq!(
        decide(&s, &path[..2], &rows, Verb::Use).outcome,
        Outcome::Hidden
    );
    // USE on a catalog flows to its schemas (rule 2), not to a table, which has no USE.
    let rows = [GrantRow {
        at: 1,
        verb: Verb::Use,
        grantee: P,
        expires_at: None,
        tag: None,
    }];
    assert_eq!(
        decide(&s, &path[..3], &rows, Verb::Use).outcome,
        Outcome::Allowed
    );
    assert_eq!(
        decide(&s, &path, &rows, Verb::Read).outcome,
        Outcome::Hidden
    );
    // CREATE does not flow.
    let rows = [
        rows[0],
        GrantRow {
            at: 1,
            verb: Verb::Create(Kind::Table),
            grantee: P,
            expires_at: None,
            tag: None,
        },
    ];
    assert_eq!(
        decide(&s, &path[..3], &rows, Verb::Create(Kind::Table)).outcome,
        Outcome::Denied
    );
}

#[test]
fn every_kind_word_reads_back() {
    for kind in Kind::ALL {
        assert_eq!(Kind::from_word(kind.word()), Some(kind));
    }
    assert_eq!(Kind::from_word("organization"), None);
}

#[test]
fn an_agent_holds_no_manage_write_secret_read_operator_admin_or_team_right() {
    let row = |at, verb, grantee| GrantRow {
        at,
        verb,
        grantee,
        expires_at: None,
        tag: None,
    };
    let mut path = data_path(Kind::Catalog);
    path[2].owner = Some(P);
    let rows = vec![
        row(1, Verb::Use, P),
        row(2, Verb::Use, P),
        row(3, Verb::Read, P),
        row(3, Verb::Write, P),
        row(3, Verb::Manage, P),
        row(1, Verb::Manage, T1),
        row(0, Verb::Run, T1),
    ];
    let mut person = subject();
    person.org_admin = true;
    person.roles = vec![(Role::Viewer, P), (Role::Operator, P), (Role::Admin, T1)];
    let agent = Subject {
        agent: true,
        ..person.clone()
    };
    // Every refused right is the person's by several sources; the agent holds none of them.
    for verb in [Verb::Write, Verb::Manage] {
        assert_eq!(
            decide(&person, &path, &rows, verb).outcome,
            Outcome::Allowed
        );
        let d = decide(&agent, &path, &rows, verb);
        assert_eq!(d.outcome, Outcome::Denied, "{verb:?}");
        assert_eq!(d.chain.last().map(|l| l.how), Some(How::Missing));
    }
    let read = decide(&agent, &path, &rows, Verb::Read);
    assert_eq!(read.outcome, Outcome::Allowed);
    assert_eq!(read.chain.last().map(|l| l.how), Some(How::Direct));
    // The operator's `CREATE CATALOG` and the team's `RUN` on the workspace.
    let workspace = &path[..1];
    for verb in [Verb::Create(Kind::Catalog), Verb::Run] {
        assert_eq!(
            decide(&person, workspace, &rows, verb).outcome,
            Outcome::Allowed
        );
        assert_eq!(
            decide(&agent, workspace, &rows, verb).outcome,
            Outcome::Denied,
            "{verb:?}"
        );
    }
    // `READ` of a secret, by its own row: the agent holds nothing else there, so the secret is hidden.
    let mut secret = data_path(Kind::Catalog);
    secret[3] = node(Kind::Secret, "acme.sales.key");
    assert_eq!(
        decide(&person, &secret, &rows, Verb::Read).outcome,
        Outcome::Allowed
    );
    assert_eq!(
        decide(&agent, &secret, &rows, Verb::Read).outcome,
        Outcome::Hidden
    );
    // The organization admin's `USE` gives an agent nothing: without membership the workspace is hidden.
    let outside = Subject {
        member: false,
        own_member: false,
        roles: Vec::new(),
        ..agent
    };
    assert_eq!(
        decide(&outside, workspace, &[], Verb::Use).outcome,
        Outcome::Hidden
    );
}

#[test]
fn a_persons_own_role_counts_only_while_it_is_a_member() {
    let path = [node(Kind::Workspace, "w"), node(Kind::Catalog, "c")];
    let person = Subject {
        person: true,
        member: false,
        own_member: false,
        roles: vec![(Role::Admin, P), (Role::Viewer, P)],
        ..subject()
    };
    for verb in [Verb::Use, Verb::Manage] {
        assert_eq!(
            decide(&person, &path[..1], &[], verb).outcome,
            Outcome::Hidden,
            "{verb:?}: a non-member's own admin binding gives nothing"
        );
    }
    // A member holds its own roles; a team's role is held without membership.
    let member = Subject {
        member: true,
        own_member: true,
        ..person.clone()
    };
    assert_eq!(
        decide(&member, &path[..1], &[], Verb::Manage).outcome,
        Outcome::Allowed
    );
    let by_team = Subject {
        roles: vec![(Role::Viewer, T1)],
        ..person.clone()
    };
    assert_eq!(
        decide(&by_team, &path, &[], Verb::Use).outcome,
        Outcome::Allowed
    );
    // A service principal has no membership: its own roles stand.
    let service = Subject {
        person: false,
        ..person
    };
    assert_eq!(
        decide(&service, &path[..1], &[], Verb::Manage).outcome,
        Outcome::Allowed
    );
}

#[test]
fn a_path_names_one_node_for_every_folder_on_it() {
    let ids = |path| folder_nodes("v", path).map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids("a/b/c.csv"), ["v/a/", "v/a/b/"]);
    assert_eq!(ids("a/b/"), ["v/a/", "v/a/b/"]);
    assert_eq!(ids("c.csv"), [""; 0]);
    assert!(folder_nodes("v", "a/b").all(|n| n.kind == Kind::VolumePath && n.owner.is_none()));
}

#[test]
fn a_grant_on_a_folder_reaches_under_it_without_use_on_the_volume() {
    let mut path = data_path(Kind::Catalog);
    path[3] = node(Kind::Volume, "v");
    path.extend(folder_nodes("v", "a/b/c.csv"));
    let row = |at, verb| GrantRow {
        at,
        verb,
        grantee: P,
        expires_at: None,
        tag: None,
    };
    let entered = [row(1, Verb::Use), row(2, Verb::Use)];
    let outcome = |rows: &[GrantRow], path: &[Node], verb| {
        let mut s = subject();
        s.member = true;
        decide(&s, path, rows, verb).outcome
    };
    let on_a = [entered[0], entered[1], row(4, Verb::Read)];
    assert_eq!(outcome(&on_a, &path, Verb::Read), Outcome::Allowed);
    assert_eq!(outcome(&on_a, &path, Verb::Write), Outcome::Denied);
    // The folder above and the volume itself are not reached.
    let on_b = [entered[0], entered[1], row(5, Verb::Read)];
    assert_eq!(outcome(&on_b, &path[..5], Verb::Read), Outcome::Hidden);
    assert_eq!(outcome(&on_b, &path[..4], Verb::Read), Outcome::Hidden);
}

/// A team that is a member lets its people enter the workspace and gives nothing more: not their own roles there, and
/// nothing to an agent.
#[test]
fn a_member_through_a_team_enters_the_workspace_and_no_more() {
    let path = [node(Kind::Workspace, "w"), node(Kind::Catalog, "c")];
    let person = Subject {
        person: true,
        own_member: false,
        roles: vec![(Role::Admin, P)],
        ..subject()
    };
    let entered = decide(&person, &path[..1], &[], Verb::Use);
    assert_eq!(entered.outcome, Outcome::Allowed);
    assert_eq!(entered.chain[0].how, How::Member);
    assert_eq!(
        decide(&person, &path[..1], &[], Verb::Manage).outcome,
        Outcome::Denied
    );
    assert_eq!(
        decide(&person, &path, &[], Verb::Use).outcome,
        Outcome::Hidden
    );
    let agent = Subject {
        person: false,
        agent: true,
        roles: Vec::new(),
        ..person
    };
    assert_eq!(
        decide(&agent, &path[..1], &[], Verb::Use).outcome,
        Outcome::Hidden
    );
}
