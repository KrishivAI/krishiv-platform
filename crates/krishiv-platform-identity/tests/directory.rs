// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a directory changes against a migrated database: its own people and teams only, the rules of the admins'
//! routes, links that are asked for, two changes at once, and the audit records with the directory's name. Needs
//! `KRISHIV_PLATFORM_TEST_DATABASE_URL`.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{Caller, HttpError};
use krishiv_platform_identity::directory::{
    Answered, By, DIRECTORY_LINK_TAKEN, Directory, Refused,
};
use krishiv_platform_identity::org::NewPerson;
use krishiv_platform_identity::people_routes::{DEACTIVATE_SELF, LAST_ADMIN};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::{person, team};
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::{Store, TenantTx};
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{PersonId, PlatformId as _, TeamId};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// The directory of these tests, and another plug-in of the same program.
const SOURCES: [&str; 2] = ["test", "other"];

struct World {
    db: TestDb,
    /// The database's store for a program with [`SOURCES`].
    store: Store,
    directory: Directory,
    recorder: Recorder,
    org: Uuid,
    asha: Uuid,
}

impl World {
    /// The organization of a setup link and its first person, Asha, an organization admin.
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, asha) = (made.org_id, made.principal_id);
        made.tx.commit().await?;
        let store = db.store.clone().with_directory_sources(&SOURCES)?;
        let directory = Directory::new(&store, "test")?;
        Ok(Self {
            db,
            store,
            directory,
            recorder: Recorder::default(),
            org,
            asha,
        })
    }

    /// Changes made as Asha.
    fn by(&self) -> By<'_> {
        self.by_person(self.asha)
    }

    fn by_person(&self, principal_id: Uuid) -> By<'_> {
        By {
            recorder: &self.recorder,
            caller: Caller {
                org_id: self.org,
                principal_id,
            },
        }
    }

    async fn tx(&self) -> Result<TenantTx, Box<dyn Error>> {
        Ok(self.store.organization(self.org).await?)
    }

    /// Adds a person linked as `external_id`.
    async fn person(&self, name: &str, external_id: &str) -> Result<PersonId, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let added = self
            .directory
            .add_person(&mut tx, self.by(), &new(name), external_id)
            .await;
        let id = done(added)?.id;
        tx.commit().await?;
        Ok(id)
    }

    /// Makes a team linked as `external_id`.
    async fn team(&self, name: &str, external_id: &str) -> Result<TeamId, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let made = self
            .directory
            .create_team(&mut tx, self.by(), name, external_id)
            .await;
        let id = done(made)?.id;
        tx.commit().await?;
        Ok(id)
    }

    /// Adds a person as an admin does, with no link.
    async fn unlinked(&self, name: &str) -> Result<PersonId, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let added = person::add(&mut tx, self.org, &new(name)).await??;
        tx.commit().await?;
        Ok(added.id)
    }

    /// Runs `sql` with the organization and `id`.
    async fn exec(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        sqlx::query(sql)
            .bind(self.org)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// `(name, email, state)` of a person.
    async fn read(&self, id: PersonId) -> Result<(String, String, String), Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let row = sqlx::query_as(
            "SELECT name, email, state FROM principals WHERE org_id = $1 AND id = $2",
        )
        .bind(self.org)
        .bind(id.as_uuid())
        .fetch_one(&mut *tx)
        .await?;
        Ok(row)
    }

    /// `(action, object's name)` of the records with the directory's name, oldest first.
    async fn records(&self) -> Result<Vec<(String, String)>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let rows = sqlx::query_as(
            "SELECT action, object_name FROM org_audit_records \
             WHERE outcome = 'allowed' AND details->>'source' = 'test' ORDER BY at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows)
    }
}

/// A new person whose address is their name's.
fn new(name: &str) -> NewPerson {
    NewPerson {
        name: name.to_owned(),
        email: address(name),
    }
}

fn address(name: &str) -> String {
    format!("{}@example.com", name.to_lowercase())
}

/// What was made; the failure or the refusal as the test's error.
fn done<T>(answer: Answered<T>) -> Result<T, Box<dyn Error>> {
    Ok(answer.map_err(|e| e.0)??)
}

/// The refusal; a change that was made is the test's error.
fn refused<T>(answer: Answered<T>) -> Result<Refused, Box<dyn Error>> {
    match answer.map_err(|e| e.0)? {
        Ok(_) => Err("the change was made".into()),
        Err(refused) => Ok(refused),
    }
}

const ACTIVE: &str = "UPDATE principals SET state = 'active' WHERE org_id = $1 AND id = $2";

#[tokio::test]
async fn a_directory_changes_its_people_and_each_change_has_a_record() -> TestResult {
    let w = World::new().await?;
    let bo = w.person("Bo", "u-1").await?;
    assert_eq!(
        w.read(bo).await?,
        ("Bo".to_owned(), address("Bo"), "pending".to_owned())
    );
    let mut tx = w.tx().await?;
    let found = w.directory.person(&mut tx, w.org, "u-1").await;
    assert_eq!(found.map_err(|e| e.0)?, Some(bo));
    for other in ["U-1", "", "u\0"] {
        let found = w.directory.person(&mut tx, w.org, other).await;
        assert_eq!(found.map_err(|e| e.0)?, None, "{other:?}");
    }
    let found = w.directory.team(&mut tx, w.org, "u-1").await;
    assert_eq!(found.map_err(|e| e.0)?, None, "a person is no team");
    tx.rollback().await?;

    // Each change twice: the second finds nothing to do and has no record.
    for expected in [true, false] {
        let mut tx = w.tx().await?;
        let changed = w
            .directory
            .rename_person(&mut tx, w.by(), bo, "Bo Li")
            .await;
        assert_eq!(done(changed)?, expected);
        tx.commit().await?;
    }
    for expected in [true, false] {
        let mut tx = w.tx().await?;
        let changed = w
            .directory
            .change_address(&mut tx, w.by(), bo, " Bo.Li@Example.com ")
            .await;
        assert_eq!(done(changed)?, expected);
        tx.commit().await?;
    }
    w.exec(ACTIVE, bo.as_uuid()).await?;
    for expected in [true, false] {
        let mut tx = w.tx().await?;
        let changed = w.directory.deactivate_person(&mut tx, w.by(), bo).await;
        assert_eq!(done(changed)?, expected);
        tx.commit().await?;
    }
    assert_eq!(w.read(bo).await?.2, "deactivated");
    for expected in [true, false] {
        let mut tx = w.tx().await?;
        let changed = w.directory.reactivate_person(&mut tx, w.by(), bo).await;
        assert_eq!(done(changed)?, expected);
        tx.commit().await?;
    }
    let (name, email, state) = w.read(bo).await?;
    assert_eq!(
        (name.as_str(), email.as_str()),
        ("Bo Li", "Bo.Li@Example.com")
    );
    assert_ne!(state, "deactivated");
    let expected = [
        ("person.add", "Bo"),
        ("person.update", "Bo Li"),
        ("person.update", "Bo Li"),
        ("person.deactivate", "Bo Li"),
        ("person.reactivate", "Bo Li"),
    ];
    assert_eq!(w.records().await?, expected.map(owned));
    Ok(())
}

fn owned((action, name): (&str, &str)) -> (String, String) {
    (action.to_owned(), name.to_owned())
}

#[tokio::test]
async fn a_directory_changes_its_teams_and_their_members() -> TestResult {
    let w = World::new().await?;
    let data = w.team("data", "g-1").await?;
    let cy = w.unlinked("Cy").await?;

    let mut tx = w.tx().await?;
    let found = w.directory.team(&mut tx, w.org, "g-1").await;
    assert_eq!(found.map_err(|e| e.0)?, Some(data));
    // A member needs no link of their own.
    let added = w.directory.add_member(&mut tx, w.by(), data, cy).await;
    assert_eq!(done(added)?.id, cy.to_string());
    tx.commit().await?;

    let mut tx = w.tx().await?;
    let again = w.directory.add_member(&mut tx, w.by(), data, cy).await;
    assert_eq!(refused(again)?, Refused::Team(team::Refused::AlreadyMember));
    tx.rollback().await?;

    for expected in [true, false] {
        let mut tx = w.tx().await?;
        let changed = w
            .directory
            .rename_team(&mut tx, w.by(), data, "insight")
            .await;
        assert_eq!(done(changed)?, expected);
        tx.commit().await?;
    }
    let mut tx = w.tx().await?;
    let removed = w.directory.remove_member(&mut tx, w.by(), data, cy).await;
    assert_eq!(done(removed)?.id, cy.to_string());
    tx.commit().await?;
    let mut tx = w.tx().await?;
    done(w.directory.delete_team(&mut tx, w.by(), data).await)?;
    tx.commit().await?;

    // The link went with the team, so the external id is free.
    w.team("data", "g-1").await?;
    let expected = [
        ("team.create", "data"),
        ("team.member_add", "data"),
        ("team.update", "insight"),
        ("team.member_remove", "insight"),
        ("team.delete", "insight"),
        ("team.create", "data"),
    ];
    assert_eq!(w.records().await?, expected.map(owned));
    Ok(())
}

#[tokio::test]
async fn what_is_not_linked_to_the_directory_is_not_changed() -> TestResult {
    let w = World::new().await?;
    let other = Directory::new(&w.store, "other")?;
    let (bo, data) = (w.person("Bo", "u-1").await?, w.team("data", "g-1").await?);
    let cy = w.unlinked("Cy").await?;
    let nobody = PersonId::from_uuid(Uuid::new_v4());
    let mut tx = w.tx().await?;
    for (directory, person) in [(&other, bo), (&w.directory, cy), (&w.directory, nobody)] {
        let by = w.by();
        let answers = [
            directory.rename_person(&mut tx, by, person, "X").await,
            directory
                .change_address(&mut tx, by, person, "x@example.com")
                .await,
            directory.deactivate_person(&mut tx, by, person).await,
            directory.reactivate_person(&mut tx, by, person).await,
        ];
        for answer in answers {
            assert_eq!(refused(answer)?, Refused::NotLinked);
        }
        let unlinked = directory.unlink_person(&mut tx, by, person).await;
        assert_eq!(refused(unlinked)?, Refused::NotLinked);
    }
    let renamed = other.rename_team(&mut tx, w.by(), data, "x").await;
    assert_eq!(refused(renamed)?, Refused::NotLinked);
    let deleted = other.delete_team(&mut tx, w.by(), data).await;
    assert_eq!(refused(deleted)?, Refused::NotLinked);
    let added = other.add_member(&mut tx, w.by(), data, cy).await;
    assert_eq!(refused(added)?, Refused::NotLinked);
    let removed = other.remove_member(&mut tx, w.by(), data, cy).await;
    assert_eq!(refused(removed)?, Refused::NotLinked);
    let unlinked = other.unlink_team(&mut tx, w.by(), data).await;
    assert_eq!(refused(unlinked)?, Refused::NotLinked);
    Ok(())
}

#[tokio::test]
async fn an_existing_person_or_team_is_linked_only_when_asked() -> TestResult {
    let w = World::new().await?;
    let cy = w.unlinked("Cy").await?;
    let mut tx = w.tx().await?;
    let added = w
        .directory
        .add_person(&mut tx, w.by(), &new("Cy"), "u-2")
        .await;
    assert_eq!(
        refused(added)?,
        Refused::Person(person::Refused::AddressTaken)
    );
    tx.rollback().await?;

    let mut tx = w.tx().await?;
    let nobody = w
        .directory
        .link_person(&mut tx, w.by(), "nobody@example.com", "u-2")
        .await;
    assert_eq!(done(nobody)?, None);
    let linked = w
        .directory
        .link_person(&mut tx, w.by(), " CY@example.com", "u-2")
        .await;
    assert_eq!(done(linked)?, Some(cy));
    tx.commit().await?;

    // One link for a person, one person for an external id.
    let other = Directory::new(&w.store, "other")?;
    for directory in [&w.directory, &other] {
        let mut tx = w.tx().await?;
        let again = directory
            .link_person(&mut tx, w.by(), "cy@example.com", "u-3")
            .await;
        assert_eq!(refused(again)?, Refused::Linked);
    }
    let mut tx = w.tx().await?;
    let taken = w
        .directory
        .link_person(&mut tx, w.by(), "asha@example.com", "u-2")
        .await;
    assert_eq!(refused(taken)?, Refused::ExternalIdTaken);
    // The other plug-in has its own external ids, and a team is no person.
    let same = other
        .link_person(&mut tx, w.by(), "asha@example.com", "u-2")
        .await;
    assert_eq!(done(same)?, Some(PersonId::from_uuid(w.asha)));
    let team = w
        .directory
        .create_team(&mut tx, w.by(), "data", "u-2")
        .await;
    let team = done(team)?.id;
    done(w.directory.unlink_team(&mut tx, w.by(), team).await)?;
    let linked = w.directory.link_team(&mut tx, w.by(), "DATA", "g-1").await;
    assert_eq!(done(linked)?, Some(team));
    let nothing = w
        .directory
        .link_team(&mut tx, w.by(), "nothing", "g-2")
        .await;
    assert_eq!(done(nothing)?, None);
    tx.commit().await?;

    let mut tx = w.tx().await?;
    done(w.directory.unlink_person(&mut tx, w.by(), cy).await)?;
    tx.commit().await?;
    let mut tx = w.tx().await?;
    let renamed = w.directory.rename_person(&mut tx, w.by(), cy, "X").await;
    assert_eq!(refused(renamed)?, Refused::NotLinked);
    tx.rollback().await?;
    assert_eq!(w.read(cy).await?.2, "pending", "they stay as they are");
    Ok(())
}

#[tokio::test]
async fn a_link_of_a_plugin_the_program_has_not_can_be_replaced() -> TestResult {
    let w = World::new().await?;
    let bo = w.person("Bo", "u-1").await?;
    let store = w.db.store.clone().with_directory_sources(&["other"])?;
    assert!(Directory::new(&store, "test").is_err());
    let other = Directory::new(&store, "other")?;
    let mut tx = w.tx().await?;
    let linked = other
        .link_person(&mut tx, w.by(), "bo@example.com", "7")
        .await;
    assert_eq!(done(linked)?, Some(bo));
    tx.commit().await?;
    let mut tx = w.tx().await?;
    let renamed = w.directory.rename_person(&mut tx, w.by(), bo, "X").await;
    assert_eq!(refused(renamed)?, Refused::NotLinked);
    Ok(())
}

#[tokio::test]
async fn the_rules_of_the_admins_routes_hold() -> TestResult {
    let w = World::new().await?;
    let bo = w.person("Bo", "u-1").await?;
    let dee = w.person("Dee", "u-2").await?;
    w.exec(ACTIVE, dee.as_uuid()).await?;

    let mut tx = w.tx().await?;
    let taken = w
        .directory
        .change_address(&mut tx, w.by(), bo, "ASHA@example.com")
        .await;
    assert_eq!(
        refused(taken)?,
        Refused::Person(person::Refused::AddressTaken)
    );
    let bad = w
        .directory
        .change_address(&mut tx, w.by(), bo, "no address")
        .await;
    assert!(matches!(
        refused(bad)?,
        Refused::Person(person::Refused::Invalid { field: "email", .. })
    ));
    let long = "x".repeat(1025);
    for id in ["", "a\nb", long.as_str()] {
        let added = w
            .directory
            .add_person(&mut tx, w.by(), &new("Eve"), id)
            .await;
        assert_eq!(refused(added)?, Refused::ExternalId, "{id:?}");
    }
    let linked = w
        .directory
        .link_person(&mut tx, w.by(), "asha@example.com", "u-3")
        .await;
    let asha = done(linked)?.ok_or("Asha is there")?;
    tx.commit().await?;

    let mut tx = w.tx().await?;
    let own = w.directory.deactivate_person(&mut tx, w.by(), asha).await;
    assert_eq!(refused(own)?, Refused::Yourself);
    let last = w
        .directory
        .deactivate_person(&mut tx, w.by_person(dee.as_uuid()), asha)
        .await;
    assert_eq!(refused(last)?, Refused::Person(person::Refused::LastAdmin));
    tx.rollback().await?;
    assert_eq!(w.read(asha).await?.2, "active");

    // A deactivated person may get an address that is taken; the reactivation refuses it.
    let mut tx = w.tx().await?;
    done(w.directory.deactivate_person(&mut tx, w.by(), dee).await)?;
    let moved = w
        .directory
        .change_address(&mut tx, w.by(), dee, "bo@example.com")
        .await;
    assert!(done(moved)?);
    let back = w.directory.reactivate_person(&mut tx, w.by(), dee).await;
    assert_eq!(
        refused(back)?,
        Refused::Person(person::Refused::AddressTaken)
    );
    Ok(())
}

/// The second change waits for the first and sees what it wrote.
#[tokio::test]
async fn two_changes_at_once_end_as_one_after_the_other() -> TestResult {
    let w = World::new().await?;
    let commit = |tx: TenantTx| async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        tx.commit().await?;
        Ok::<(), Box<dyn Error>>(())
    };

    // One external id for two people.
    let (mut first, mut second) = (w.tx().await?, w.tx().await?);
    let bo = w
        .directory
        .add_person(&mut first, w.by(), &new("Bo"), "u-1")
        .await;
    let bo = done(bo)?.id;
    let eve = new("Eve");
    let (late, committed) = tokio::join!(
        w.directory.add_person(&mut second, w.by(), &eve, "u-1"),
        commit(first)
    );
    committed?;
    assert_eq!(refused(late)?, Refused::ExternalIdTaken);
    second.rollback().await?;

    // An unlink, and a rename that waits for it.
    let (mut first, mut second) = (w.tx().await?, w.tx().await?);
    done(w.directory.unlink_person(&mut first, w.by(), bo).await)?;
    let (late, committed) = tokio::join!(
        w.directory.rename_person(&mut second, w.by(), bo, "X"),
        commit(first)
    );
    committed?;
    assert_eq!(refused(late)?, Refused::NotLinked);
    second.rollback().await?;

    // Two links of one team.
    let team = w.team("data", "g-1").await?;
    let mut tx = w.tx().await?;
    done(w.directory.unlink_team(&mut tx, w.by(), team).await)?;
    tx.commit().await?;
    let (mut first, mut second) = (w.tx().await?, w.tx().await?);
    let linked = w
        .directory
        .link_team(&mut first, w.by(), "data", "g-2")
        .await;
    assert_eq!(done(linked)?, Some(team));
    let (late, committed) = tokio::join!(
        w.directory.link_team(&mut second, w.by(), "data", "g-3"),
        commit(first)
    );
    committed?;
    assert_eq!(refused(late)?, Refused::Linked);
    Ok(())
}

#[tokio::test]
async fn a_name_that_is_no_plugins_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    for bad in [&["Test"][..], &["a", "a"], &[""], &["a_b"]] {
        let store = db.store.clone().with_directory_sources(bad);
        assert!(store.is_err(), "{bad:?}");
    }
    assert!(Directory::new(&db.store, "test").is_err());
    Ok(())
}

#[test]
fn a_refusal_becomes_the_answer_of_a_plugins_route() {
    for (refused, status, class) in [
        (Refused::NotLinked, 404, None),
        (Refused::Linked, 409, Some(DIRECTORY_LINK_TAKEN)),
        (Refused::ExternalIdTaken, 409, Some(DIRECTORY_LINK_TAKEN)),
        (Refused::Yourself, 400, Some(DEACTIVATE_SELF)),
        (
            Refused::Person(person::Refused::LastAdmin),
            409,
            Some(LAST_ADMIN),
        ),
        (Refused::Team(team::Refused::NotFound), 404, None),
    ] {
        let answer = HttpError::from(refused).0;
        assert_eq!((answer.status(), answer.class()), (status, class));
    }
    assert_eq!(HttpError::from(Refused::ExternalId).0.status(), 400);
}
