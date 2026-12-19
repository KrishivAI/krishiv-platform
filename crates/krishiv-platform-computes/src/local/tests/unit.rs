// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Unit tests of the `local` backend.

use crate::local::*;

#[test]
fn a_record_of_another_boot_is_not_of_this_one_and_an_unknown_boot_is_compared_by_pid_alone() {
    let now = boot_id();
    assert!(same_boot(None));
    assert!(same_boot(now.as_deref()));
    assert_eq!(
        same_boot(Some("00000000-0000-4000-8000-000000000000")),
        now.is_none(),
        "a different boot id is another boot whenever this one reads"
    );
}

#[test]
fn proc_stat_reads_a_name_with_parentheses_and_spaces() {
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    let (state, start) = proc_stat(me).unwrap_or(('?', 0));
    assert!(start > 0, "start time {start}");
    assert_ne!(state, 'Z');
    assert!(alive(me, start));
    assert!(
        !alive(me, start + 1),
        "another start time is another process"
    );
    assert_eq!(proc_stat(-1), None);
}

#[test]
fn a_stat_record_whose_name_is_not_utf8_still_parses() {
    let mut stat = b"4242 (en\xffgi) ne) S".to_vec();
    for field in 4..=22 {
        stat.extend_from_slice(format!(" {field}").as_bytes());
    }
    assert_eq!(
        krishiv_platform_backend_common::procfs::parse_stat(&stat),
        Some(('S', 22))
    );
    assert_eq!(
        krishiv_platform_backend_common::procfs::parse_stat(b"4242 (no close S 1"),
        None
    );
}

#[test]
fn a_leader_recorded_in_another_boot_is_not_alive() {
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    let (_, start) = proc_stat(me).unwrap_or(('?', 0));
    let mut s = StateFile {
        pid: me,
        start_ticks: start,
        started_at: Timestamp::UNIX_EPOCH,
        ready_at: None,
        finished_at: None,
        code: None,
        writer: None,
        boot_id: boot_id(),
        writer_lost: None,
    };
    assert!(s.leader_alive(), "this boot, this process");
    s.boot_id = None;
    assert!(
        s.leader_alive(),
        "a record without a boot id falls back to pid and ticks"
    );
    if boot_id().is_some() {
        s.boot_id = Some("00000000-0000-4000-8000-000000000000".into());
        assert!(
            !s.leader_alive(),
            "pid and ticks of another boot name no process of this one"
        );
    }
}

#[test]
fn a_reference_of_another_backend_is_foreign() {
    let mut m = serde_json::Map::new();
    m.insert("backend".into(), Value::from("docker"));
    m.insert("member".into(), Value::from(Uuid::nil().to_string()));
    assert!(matches!(
        ref_member(&BackendRef::from_object(m)),
        Err(BackendError::ForeignRef { .. })
    ));
}

#[test]
fn files_round_trip() {
    let file = MemberFile {
        install: Uuid::from_u128(1),
        member: MemberId(Uuid::from_u128(2)),
        connect_port: 7000,
        admin_port: 7001,
        binary: PathBuf::from("/opt/krishiv/bin/krishiv"),
        args: vec!["server".into(), "--port".into(), "7001".into()],
        limits: Some((1 << 30, 1500)),
        run_as: Some(2001),
    };
    let Value::Object(o) = file.to_json() else {
        unreachable!("an object")
    };
    assert_eq!(MemberFile::from_json(&o), Ok(file.clone()));
    // A file written before `run_as` was kept runs as `platformd`'s user; a negative uid is refused.
    let mut older = o.clone();
    older.remove("run_as");
    assert_eq!(
        MemberFile::from_json(&older),
        Ok(MemberFile {
            run_as: None,
            ..file
        })
    );
    let mut bad = o;
    bad.insert("run_as".into(), Value::from(-1));
    assert!(MemberFile::from_json(&bad).is_err());
    let state = StateFile {
        pid: 42,
        start_ticks: 99,
        started_at: Timestamp::from_second(1_700_000_000).unwrap_or(Timestamp::UNIX_EPOCH),
        ready_at: None,
        finished_at: Some(Timestamp::UNIX_EPOCH),
        code: Some(143),
        writer: Some((43, 100)),
        boot_id: Some("5b0c1d6e-0000-4000-8000-000000000001".into()),
        writer_lost: Some(WriterLost {
            exit_status: Some(137),
        }),
    };
    let Value::Object(o) = state.to_json() else {
        unreachable!("an object")
    };
    assert_eq!(StateFile::from_json(&o), Ok(state.clone()));
    // A file written before the writer existed reads as a member without one.
    let mut older = o;
    older.remove("writer_pid");
    older.remove("writer_start_ticks");
    older.remove("boot_id");
    older.remove("writer_lost");
    older.remove("writer_exit_status");
    assert_eq!(
        StateFile::from_json(&older),
        Ok(StateFile {
            writer: None,
            boot_id: None,
            writer_lost: None,
            ..state
        })
    );
}
