// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Rights taken away, from the event in the outbox to the sandbox that stops.

use std::time::Duration;

use krishiv_platform_store::outbox::relay::Relay;
use krishiv_platform_store::outbox::{self, NewEvent};

use super::*;

/// The owner of the bench's sandboxes.
const OWNER: Uuid = Uuid::from_u128(3);

/// An organization's event, written and given its position.
async fn event(bench: &Bench, org: OrgId, kind: &str, subject: Uuid, data: &str) -> TestResult {
    let mut tx = bench.db.store.organization(org.as_uuid()).await?;
    let event = NewEvent {
        id: Uuid::now_v7(),
        kind: kind.to_owned(),
        workspace_id: None,
        subject_type: "principal".to_owned(),
        subject_id: subject,
        seq: 1,
        actor: r#"{"kind": "person"}"#.to_owned(),
        data: data.to_owned(),
        schema: 1,
    };
    outbox::append(&mut tx, &event).await?;
    tx.commit().await?;
    let mut relay = Relay::new(bench.db.store.clone(), bench.clock.clone(), Uuid::new_v4())
        .with_timing(
            SignedDuration::from_secs(2),
            1000,
            Duration::from_secs(3600),
        );
    relay.pass().await?;
    Ok(())
}

async fn states(
    manager: &Manager,
    key: SandboxKey,
) -> Result<(SandboxState, Option<StopReason>), ApiError> {
    let view = manager.get(key).await?;
    Ok((view.state, view.stop))
}

#[tokio::test]
async fn a_removed_owners_sandboxes_stop_and_no_others() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let removed = bench.start(&manager, bench.session()).await?;
    let mut other = bench.task();
    other.owner = SandboxOwner::Person(PersonId::from_uuid(Uuid::from_u128(30)));
    let other = bench.start(&manager, other).await?;
    let (org, workspace) = workspace(&bench.db, LABELS[1]).await?;
    let mut elsewhere = bench.task();
    (elsewhere.org, elsewhere.workspace) = (org, workspace);
    let elsewhere = bench.start(&manager, elsewhere).await?;
    manager.0.revocations().await?;

    let gone = r#"{"state": "deactivated"}"#;
    event(&bench, bench.org, "principal.state_changed", OWNER, gone).await?;
    manager.0.revocations().await?;
    let admin = Some(StopReason::Admin);
    assert_eq!(
        states(&manager, removed).await?,
        (SandboxState::Stopping, admin)
    );
    assert_eq!(
        states(&manager, other).await?,
        (SandboxState::Running, None)
    );
    assert_eq!(
        states(&manager, elsewhere).await?,
        (SandboxState::Running, None)
    );
    pass(&manager).await?;
    assert_eq!(
        states(&manager, removed).await?,
        (SandboxState::Destroyed, admin)
    );
    Ok(())
}

#[tokio::test]
async fn a_lost_right_has_the_identity_asked_for_again() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    manager.0.revocations().await?;
    bench.advance(10);
    pass(&manager).await?;
    bench.world.said();

    // Another organization's event asks nothing of this one.
    let (org, _) = workspace(&bench.db, LABELS[1]).await?;
    bench.world.state().identity = Some(IdentityError::Refused);
    event(&bench, org, "membership.ended", OWNER, "{}").await?;
    manager.0.revocations().await?;
    bench.advance(10);
    pass(&manager).await?;
    assert_eq!(states(&manager, key).await?, (SandboxState::Running, None));

    event(&bench, bench.org, "membership.ended", OWNER, "{}").await?;
    manager.0.revocations().await?;
    bench.advance(10);
    pass(&manager).await?;
    let (_, stop) = states(&manager, key).await?;
    assert_eq!(stop, Some(StopReason::Admin));
    Ok(())
}

#[tokio::test]
async fn a_task_without_its_right_stops_and_the_next_one_gets_nothing() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.task()).await?;
    manager.0.revocations().await?;
    bench.world.said();
    bench.world.state().identity = Some(IdentityError::Refused);
    event(&bench, bench.org, "membership.ended", OWNER, "{}").await?;
    manager.0.revocations().await?;
    bench.advance(10);
    pass(&manager).await?;
    let (_, stop) = states(&manager, key).await?;
    assert_eq!(stop, Some(StopReason::Admin));

    let next = bench.task();
    let key = next.key();
    manager.create(next).await?;
    bench.until(&manager, key, SandboxState::Stopping).await?;
    assert_eq!(
        states(&manager, key).await?,
        (SandboxState::Stopping, Some(StopReason::Admin))
    );
    let said = bench.world.said();
    assert!(!said.iter().any(|s| s.starts_with("files")), "{said:?}");
    Ok(())
}

#[tokio::test]
async fn events_removed_unread_have_everyone_ask_again() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    bench.start(&manager, bench.session()).await?;
    manager.0.revocations().await?;
    // The first read does not know what came before it.
    assert!(manager.0.renewals.count() == 0);
    bench.advance(10);
    pass(&manager).await?;
    assert!(manager.0.renewals.count() > 0);
    manager.0.revocations().await?;
    assert!(manager.0.renewals.count() > 0);

    let mut tx = bench.db.store.cross_organization().await?;
    sqlx::query("UPDATE outbox_floor SET removing_through = 900, removed_through = 900")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    manager.0.revocations().await?;
    assert!(manager.0.renewals.count() == 0);
    bench.advance(10);
    pass(&manager).await?;
    // Read once, and not again at every turn although no event is left.
    manager.0.revocations().await?;
    assert!(manager.0.renewals.count() > 0);
    Ok(())
}

#[tokio::test]
async fn files_asked_for_before_a_right_was_lost_do_not_count() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    manager.0.revocations().await?;
    let row = bench.row(key).await?;
    let renewals = &manager.0.renewals;
    let before = renewals.epoch();
    event(&bench, bench.org, "grant.revoked", OWNER, "{}").await?;
    manager.0.revocations().await?;
    let later = bench.now() + SignedDuration::from_mins(5);
    renewals.put(&row, later, before);
    assert!(renewals.due(&row, bench.now()));
    renewals.put(&row, later, renewals.epoch());
    assert!(!renewals.due(&row, bench.now()));
    Ok(())
}

#[tokio::test]
async fn a_sandbox_that_does_not_answer_does_not_outlive_its_owners_rights() -> TestResult {
    let bench = Bench::new().await?;
    let manager = bench.manager();
    let key = bench.start(&manager, bench.session()).await?;
    manager.0.revocations().await?;
    bench.world.state().agent_down = true;
    bench.world.state().identity = Some(IdentityError::Refused);
    bench.advance(10);
    pass(&manager).await?;
    let (_, stop) = states(&manager, key).await?;
    assert_eq!(stop, Some(StopReason::Admin));
    Ok(())
}
