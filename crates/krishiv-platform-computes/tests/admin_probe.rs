// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The production readiness probe (`local::AdminProbe`) against the fake engine's admin service, without TLS:
//! each.6's readings that needs no pinned name. The TLS half (the below-the-floor reading, a wrong name) is in
//! platformd's `compute_specs` tests, which hold the install authority.

use std::error::Error;

use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_computes::local::{AdminProbe, Identity, ReadyProbe, server_name};
use krishiv_platform_engine_client::fake::{self, Admin};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

fn member() -> MemberId {
    MemberId(Uuid::new_v4())
}

#[tokio::test]
async fn a_ready_member_reporting_its_id_is_that_member_and_a_wrong_id_is_another() -> TestResult {
    let (fake, admin) = fake::serve().await?;
    let probe = AdminProbe::plain();
    let m = member();
    fake.lock().admin = Admin {
        revision: 6,
        member_id: m.0.to_string(),
        not_ready: false,
        ..Admin::default()
    };
    assert_eq!(
        probe.probe(admin, m).await,
        Some(Identity { member: Some(m) })
    );
    let other = member();
    fake.lock().admin.member_id = other.0.to_string();
    assert_eq!(
        probe.probe(admin, m).await,
        Some(Identity {
            member: Some(other)
        }),
        "the report, not the expectation"
    );
    // An empty or malformed id is a report of no member: answered wrong, never this member.
    for text in ["", "not-a-uuid"] {
        fake.lock().admin.member_id = text.into();
        assert_eq!(
            probe.probe(admin, m).await,
            Some(Identity { member: None }),
            "{text:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn not_ready_below_the_floor_without_tls_or_nothing_there_is_unreported() -> TestResult {
    let (fake, admin) = fake::serve().await?;
    let probe = AdminProbe::plain();
    let m = member();
    fake.lock().admin = Admin {
        revision: 6,
        member_id: m.0.to_string(),
        not_ready: true,
        ..Admin::default()
    };
    assert_eq!(probe.probe(admin, m).await, None, "not ready");
    // Below revision 6 the report has no id: without a verified name nothing identifies the member.
    fake.lock().admin = Admin {
        revision: 5,
        member_id: String::new(),
        not_ready: false,
        ..Admin::default()
    };
    assert_eq!(probe.probe(admin, m).await, None, "below the floor, no TLS");
    let nothing = {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.local_addr()?
    };
    assert_eq!(probe.probe(nothing, m).await, None, "no server");
    Ok(())
}

#[test]
fn the_server_name_is_one_dns_label_per_member() {
    let m = member();
    let name = server_name(m);
    assert_eq!(name, format!("m-{}", m.0));
    assert!(name.len() <= 63);
    assert_ne!(name, server_name(member()));
}
