// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rules of slots that need no store.

#![expect(clippy::unwrap_used, reason = "tests")]

use super::*;
use crate::seams::{DatasetKind, Member};
use crate::slot_seams::ChangeRead;

const CONNECTION: Uuid = Uuid::from_u128(7);

fn read(object: &str, publication: Option<&str>) -> ChangeRead {
    ChangeRead {
        connection: "shop".to_owned(),
        object: object.to_owned(),
        mode: "snapshot_then_changes".to_owned(),
        publication: publication.map(str::to_owned),
    }
}

fn member(name: &str, class: DatasetClass, changes: Vec<ChangeRead>) -> Member {
    Member {
        name: name.to_owned(),
        kind: DatasetKind::StreamingTable,
        class,
        operators_match: true,
        reasons: Vec::new(),
        lints: Vec::new(),
        columns: Vec::new(),
        reads: Vec::new(),
        user_code: false,
        check_actions: Vec::new(),
        checks: Vec::new(),
        auto_cdc: false,
        connections: vec!["shop".to_owned()],
        changes,
    }
}

fn run(members: Vec<Member>) -> DryRun {
    DryRun {
        graph: "graph".to_owned(),
        fingerprint: "print".to_owned(),
        compared_with: None,
        members,
    }
}

fn source(dataset: &str) -> Source {
    Source {
        dataset: dataset.to_owned(),
        table_id: None,
        name: "shop".to_owned(),
        path: None,
        policy_version: 0,
        connection_id: Some(CONNECTION),
    }
}

fn planned(action: SlotAction) -> PlannedSlot {
    PlannedSlot {
        action,
        connection_id: ConnectionId::from_uuid(CONNECTION).to_string(),
        slot_name: "krishiv_a".to_owned(),
        publication: "krishiv_a".to_owned(),
        publication_mode: PublicationMode::Managed,
        server: "db.example.com:5432".to_owned(),
        database: "shop".to_owned(),
        tables: vec!["public.orders".to_owned()],
        wal_limit_bytes: None,
    }
}

fn yes(action: SlotAction) -> SlotConfirmation {
    SlotConfirmation {
        action,
        connection_id: ConnectionId::from_uuid(CONNECTION).to_string(),
        slot_name: "krishiv_a".to_owned(),
        publication: "krishiv_a".to_owned(),
        server: "db.example.com:5432".to_owned(),
        database: "shop".to_owned(),
    }
}

fn held(standing: SlotStanding) -> HeldSlot {
    HeldSlot {
        id: Uuid::from_u128(1),
        connection_id: CONNECTION,
        slot_name: "krishiv_a".to_owned(),
        publication: "krishiv_a".to_owned(),
        managed: true,
        server: "db.example.com:5432".to_owned(),
        database: "shop".to_owned(),
        standing,
        begun: true,
        retained_wal_bytes: Some(10),
        safe_wal_size: Some(600),
        wal_rate: Some(10),
    }
}

#[test]
fn the_name_of_a_slot_needs_no_quotes() {
    let name = slot_name(Uuid::from_u128(u128::MAX));
    assert_eq!(name.len(), 34, "{name}");
    assert!(
        name.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
        "{name}"
    );
    assert_ne!(name, slot_name(Uuid::from_u128(1)));
}

#[test]
fn one_connection_is_read_once_for_all_datasets() {
    let members = vec![
        member(
            "orders",
            DatasetClass::Added,
            vec![read("public.orders", None)],
        ),
        member(
            "items",
            DatasetClass::Added,
            vec![read("public.items", None)],
        ),
        member("old", DatasetClass::Removed, vec![read("public.old", None)]),
    ];
    let reads = reads_of(&run(members), &[source("orders"), source("items")]).unwrap();
    assert_eq!(reads.len(), 1);
    let objects: Vec<&str> = reads[&CONNECTION]
        .tables
        .iter()
        .map(|table| table.object.as_str())
        .collect();
    assert_eq!(objects, ["public.items", "public.orders"]);
}

#[test]
fn flows_that_contradict_each_other_are_refused() {
    let two = vec![
        member("a", DatasetClass::Added, vec![read("public.a", None)]),
        member(
            "b",
            DatasetClass::Added,
            vec![read("public.b", Some("theirs"))],
        ),
    ];
    let refused = reads_of(&run(two), &[source("a"), source("b")]).unwrap_err();
    assert_eq!(refused.class(), Some(FLOW_UNSUPPORTED));

    let twice = vec![read("public.a", None), read("public.a", None)];
    let twice = vec![member("a", DatasetClass::Added, twice)];
    let refused = reads_of(&run(twice), &[source("a")]).unwrap_err();
    assert_eq!(refused.class(), Some(FLOW_UNSUPPORTED));
}

#[test]
fn a_pipeline_reads_at_most_five_hundred_tables() {
    let reads = |count: usize| {
        let changes = (0..count).map(|n| read(&format!("public.t{n}"), None));
        vec![member("all", DatasetClass::Added, changes.collect())]
    };
    assert!(reads_of(&run(reads(MAX_STREAMS)), &[source("all")]).is_ok());
    assert!(reads_of(&run(reads(MAX_STREAMS + 1)), &[source("all")]).is_err());
}

#[test]
fn a_read_through_an_unknown_connection_is_never_passed_over() {
    let members = vec![member(
        "a",
        DatasetClass::Added,
        vec![read("public.a", None)],
    )];
    assert!(reads_of(&run(members), &[]).is_err());
}

#[test]
fn each_change_of_a_slot_needs_its_own_yes() {
    let plan = [planned(SlotAction::Create)];
    assert!(confirmed(&[], &[]).is_ok());
    assert!(confirmed(&plan, &[yes(SlotAction::Create)]).is_ok());

    let open = confirmed(&plan, &[]).unwrap_err();
    assert_eq!(open.class(), Some(CONFIRMATION_REQUIRED));

    // A yes to something else is no yes.
    assert!(confirmed(&plan, &[yes(SlotAction::Drop)]).is_err());
    let other = SlotConfirmation {
        publication: "theirs".to_owned(),
        ..yes(SlotAction::Create)
    };
    assert!(confirmed(&plan, &[other]).is_err());
    let elsewhere = SlotConfirmation {
        database: "billing".to_owned(),
        ..yes(SlotAction::Create)
    };
    assert!(confirmed(&plan, &[elsewhere]).is_err());
    let elsewhere = SlotConfirmation {
        server: "db2.example.com:5432".to_owned(),
        ..yes(SlotAction::Create)
    };
    assert!(confirmed(&plan, &[elsewhere]).is_err());
    assert!(confirmed(&[], &[yes(SlotAction::Create)]).is_err());
}

#[test]
fn a_sync_does_nothing_to_the_slot_that_was_not_told() {
    let (drop, create) = (planned(SlotAction::Drop), planned(SlotAction::Create));
    let both = [drop.clone(), create.clone()];
    assert!(told(&[], &[]).is_ok());
    assert!(told(&[], &both).is_ok(), "less than was told");
    assert!(told(&both[1..], &both).is_ok(), "the drop is under way");
    let more = PlannedSlot {
        tables: Vec::new(),
        wal_limit_bytes: Some(1),
        ..create.clone()
    };
    assert!(told(&[more], &both).is_ok());

    let unsaid = told(&both, &[]).unwrap_err();
    assert_eq!(unsaid.class(), Some(CONFIRMATION_REQUIRED));
    assert!(told(&both, &both[1..]).is_err());
    let elsewhere = PlannedSlot {
        database: "billing".to_owned(),
        ..create.clone()
    };
    assert!(told(&[elsewhere], &both).is_err());
    let elsewhere = PlannedSlot {
        server: "db.example.com:5433".to_owned(),
        ..create
    };
    assert!(told(&[elsewhere], &both).is_err());
}

#[test]
fn a_slot_on_its_way_out_stops_a_deploy() {
    for standing in [SlotStanding::Usable, SlotStanding::Lost] {
        assert!(in_the_way(&held(standing)).is_ok(), "{standing:?}");
    }
    for standing in [SlotStanding::Dropping, SlotStanding::Orphaned] {
        let refused = in_the_way(&held(standing)).unwrap_err();
        assert_eq!(refused.class(), Some(SLOT_ORPHANED), "{standing:?}");
    }
}

#[test]
fn the_name_of_the_slot_is_typed_to_let_it_go() {
    let slot = held(SlotStanding::Usable);
    let named = |held: &[&HeldSlot], given| named("krishiv_a", held, given, "text");
    assert!(named(&[], None).is_ok());
    assert!(named(&[], Some("krishiv_a")).is_ok());
    assert!(named(&[], Some("krishiv_b")).is_err(), "another pipeline's");
    assert!(named(&[&slot], Some("krishiv_a")).is_ok());
    let missing = named(&[&slot], None).unwrap_err();
    assert_eq!(missing.class(), Some(CONFIRMATION_REQUIRED));
    let wrong = named(&[&slot], Some("krishiv_b")).unwrap_err();
    assert_ne!(wrong.class(), Some(CONFIRMATION_REQUIRED));
}

#[test]
fn the_time_of_a_loss_is_told_only_where_it_is_known() {
    let slot = held(SlotStanding::Usable);
    // 600 bytes of room at 10 bytes a second are a minute.
    assert_eq!(
        at_stake(&slot, 0)["loss_expected_at"],
        json!(time_text(60_000_000).unwrap())
    );
    for (room, rate) in [(None, Some(10)), (Some(600), None), (Some(600), Some(0))] {
        let slot = HeldSlot {
            safe_wal_size: room,
            wal_rate: rate,
            ..slot.clone()
        };
        assert_eq!(at_stake(&slot, 0)["loss_expected_at"], Value::Null);
    }
}
