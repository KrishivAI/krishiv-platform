// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Notices (`identity-access.md` section 8): a person is told once, in the transaction of the change, with an event
//! of its own; they read and dismiss their own notices only; and only a workspace's members are reached in it.

use std::error::Error;

use krishiv_platform_store::notices::{self, EVENT, EVENT_SUBJECT, Kind, NewNotice, Notice};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    /// Workspace members.
    ada: Uuid,
    ben: Uuid,
    /// In the organization, in no workspace.
    outsider: Uuid,
    /// A team of `ben`, `outsider` and `left`.
    team: Uuid,
    /// A member that is not a person.
    robot: Uuid,
    /// A member who was deactivated.
    left: Uuid,
    /// The second organization and its person.
    other: Uuid,
    eve: Uuid,
}

async fn organization(db: &TestDb, name: &str) -> TestResult<Uuid> {
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(org)
}

async fn principal(tx: &mut TenantTx, org: Uuid, kind: &str, name: &str) -> TestResult<Uuid> {
    let id = Uuid::new_v4();
    let email = (kind == "person").then(|| format!("{name}@example.com"));
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, $3, $4, $4, $5, $5)",
    )
    .bind(org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .bind(email)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

async fn world() -> TestResult<World> {
    let db = TestDb::new().await?;
    let (org, other) = (organization(&db, "a").await?, organization(&db, "b").await?);
    let mut tx = db.store.organization(other).await?;
    let eve = principal(&mut tx, other, "person", "eve").await?;
    tx.commit().await?;

    let ws = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'main')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'main', 'main', 'main', 'local')",
    )
    .bind(org)
    .bind(ws)
    .execute(&mut *tx)
    .await?;
    let ada = principal(&mut tx, org, "person", "ada").await?;
    let ben = principal(&mut tx, org, "person", "ben").await?;
    let outsider = principal(&mut tx, org, "person", "outsider").await?;
    let left = principal(&mut tx, org, "person", "left").await?;
    let team = principal(&mut tx, org, "team", "team").await?;
    let robot = principal(&mut tx, org, "service", "robot").await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(left)
        .execute(&mut *tx)
        .await?;
    for person in [ben, outsider, left] {
        sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
            .bind(org)
            .bind(team)
            .bind(person)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for member in [ada, ben, robot, left] {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        ada,
        ben,
        outsider,
        team,
        robot,
        left,
        other,
        eve,
    })
}

fn shared(ws: Uuid) -> NewNotice<'static> {
    NewNotice {
        kind: Kind::ShareReceived,
        workspace: Some(ws),
        subject_kind: "table",
        subject_id: "tbl_1",
        actor: r#"{"kind": "person"}"#,
    }
}

impl World {
    /// Writes `notice` in a transaction of its own.
    async fn tell(&self, notice: &NewNotice<'_>, people: &[Uuid]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        notices::write(&mut tx, notice, people).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn list(
        &self,
        org: Uuid,
        person: Uuid,
        after: Option<(&str, Uuid)>,
        limit: i64,
    ) -> TestResult<Vec<Notice>> {
        let mut tx = self.db.store.organization(org).await?;
        Ok(notices::list(&mut tx, person, after, limit).await?)
    }

    async fn dismiss(&self, org: Uuid, person: Uuid, id: Uuid) -> TestResult<bool> {
        let mut tx = self.db.store.organization(org).await?;
        let done = notices::dismiss(&mut tx, person, id).await?;
        tx.commit().await?;
        Ok(done)
    }

    /// The organization's outbox: type, subject type, subject and data.
    async fn events(&self) -> TestResult<Vec<(String, String, Uuid, serde_json::Value)>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let rows: Vec<(String, String, Uuid, String)> = sqlx::query_as(
            "SELECT type, subject_type, subject_id, data::text FROM outbox ORDER BY subject_id",
        )
        .fetch_all(&mut *tx)
        .await?;
        rows.into_iter()
            .map(|(kind, subject, id, data)| Ok((kind, subject, id, serde_json::from_str(&data)?)))
            .collect()
    }
}

#[tokio::test]
async fn each_person_is_told_once_with_an_event_of_their_own() -> TestResult {
    let w = world().await?;
    w.tell(&shared(w.ws), &[w.ada, w.ben, w.ada]).await?;
    w.tell(&shared(w.ws), &[]).await?;

    let mut ids = Vec::new();
    for person in [w.ada, w.ben] {
        let list = w.list(w.org, person, None, 10).await?;
        let [one] = list.as_slice() else {
            return Err(format!("one notice each: {list:?}").into());
        };
        assert_eq!(
            (one.workspace_id, one.kind.as_str()),
            (Some(w.ws), "share.received")
        );
        assert_eq!(
            (one.subject_kind.as_str(), one.subject_id.as_str()),
            ("table", "tbl_1")
        );
        assert_eq!(one.dismissed_at, None);
        ids.push((one.id, person));
    }
    ids.sort_unstable();
    let events = w.events().await?;
    assert_eq!(events.len(), 2);
    for ((kind, subject, id, data), (notice, person)) in events.iter().zip(&ids) {
        assert_eq!((kind.as_str(), subject.as_str()), (EVENT, EVENT_SUBJECT));
        assert_eq!(id, notice);
        assert_eq!(data["kind"], "share.received");
        assert_eq!(data["principal_id"], person.to_string());
    }
    Ok(())
}

#[tokio::test]
async fn a_notice_goes_with_the_transaction_of_its_change() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    notices::write(&mut tx, &shared(w.ws), &[w.ada]).await?;
    tx.rollback().await?;
    assert_eq!(w.list(w.org, w.ada, None, 10).await?, []);
    assert_eq!(w.events().await?, []);

    // Another workspace than the transaction's is refused, as it is for an event.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    assert!(
        notices::write(&mut tx, &shared(Uuid::new_v4()), &[w.ada])
            .await
            .is_err()
    );
    drop(tx);
    // Another organization's person is nobody here.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let refused = notices::write(&mut tx, &shared(w.ws), &[w.ada, w.eve]).await;
    assert!(matches!(refused, Err(StoreError::Database(_))));
    drop(tx);
    assert_eq!(w.list(w.org, w.ada, None, 10).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_person_reads_their_own_newest_first_and_page_by_page() -> TestResult {
    let w = world().await?;
    // Three in one transaction have one time, so the id decides between them.
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    for subject_id in ["1", "2", "3"] {
        let notice = NewNotice {
            subject_id,
            ..shared(w.ws)
        };
        notices::write(&mut tx, &notice, &[w.ada]).await?;
    }
    tx.commit().await?;
    let account = NewNotice {
        kind: Kind::CredentialEnrolled,
        workspace: None,
        subject_id: "4",
        ..shared(w.ws)
    };
    w.tell(&account, &[w.ada]).await?;
    w.tell(&shared(w.ws), &[w.ben]).await?;

    let all = w.list(w.org, w.ada, None, 10).await?;
    let subjects: Vec<_> = all.iter().map(|n| n.subject_id.as_str()).collect();
    assert_eq!(subjects, ["4", "3", "2", "1"]);

    let mut paged: Vec<Notice> = Vec::new();
    loop {
        let after = paged.last().map(|n| (n.created_at.as_str(), n.id));
        let page = w.list(w.org, w.ada, after, 1).await?;
        if page.is_empty() {
            break;
        }
        assert!(paged.len() < all.len(), "a page repeats");
        paged.extend(page);
    }
    assert_eq!(paged, all);
    // Nobody else's: not another person's, not from another organization.
    assert_eq!(w.list(w.org, w.outsider, None, 10).await?, []);
    assert_eq!(w.list(w.other, w.ada, None, 10).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_dismissed_notice_keeps_its_first_time_and_is_its_persons_only() -> TestResult {
    let w = world().await?;
    w.tell(&shared(w.ws), &[w.ada]).await?;
    let id = w.list(w.org, w.ada, None, 1).await?[0].id;

    assert!(!w.dismiss(w.org, w.ben, id).await?, "another person");
    assert!(
        !w.dismiss(w.other, w.ada, id).await?,
        "another organization"
    );
    assert!(!w.dismiss(w.org, w.ada, Uuid::new_v4()).await?);
    assert_eq!(w.list(w.org, w.ada, None, 1).await?[0].dismissed_at, None);

    assert!(w.dismiss(w.org, w.ada, id).await?);
    let first = w.list(w.org, w.ada, None, 1).await?[0].dismissed_at.clone();
    assert!(first.is_some(), "a dismissed notice is still listed");
    assert!(w.dismiss(w.org, w.ada, id).await?);
    assert_eq!(w.list(w.org, w.ada, None, 1).await?[0].dismissed_at, first);
    Ok(())
}

#[tokio::test]
async fn only_the_workspaces_active_people_are_reached() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let mut both = vec![w.ada, w.ben];
    both.sort_unstable();
    for (asked, reached) in [
        (vec![w.ada], vec![w.ada]),
        (vec![w.team], vec![w.ben]),
        (vec![w.ada, w.ben, w.team], both),
        (vec![w.outsider, w.robot, w.left, w.eve], vec![]),
        (vec![], vec![]),
    ] {
        assert_eq!(
            notices::members_reached(&mut tx, w.ws, &asked).await?,
            reached
        );
    }
    let elsewhere = notices::members_reached(&mut tx, Uuid::new_v4(), &[w.ada]).await?;
    assert_eq!(elsewhere, Vec::<Uuid>::new());
    Ok(())
}

/// The table takes every kind of the closed list.
#[tokio::test]
async fn every_kind_is_written() -> TestResult {
    let w = world().await?;
    for kind in Kind::ALL {
        w.tell(
            &NewNotice {
                kind,
                ..shared(w.ws)
            },
            &[w.ada],
        )
        .await?;
    }
    let list = w.list(w.org, w.ada, None, 10).await?;
    let written: Vec<_> = list.iter().rev().map(|n| n.kind.as_str()).collect();
    assert_eq!(written, Kind::ALL.map(Kind::word));
    Ok(())
}
