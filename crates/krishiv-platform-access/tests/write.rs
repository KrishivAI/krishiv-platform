// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `grant_write` (ID1-6) against a real database: the adds and
//! removes, the two versions, the records and events of a change, nothing for a call that changes nothing, the
//! `If-Match` compare, adds and removes on a securable in the trash, rule 8's grant-time half over every verb and kind, and two writers of one object, and the notices of what is added.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_access::decision::{Kind, Verb, never_an_agents};
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_access::write::{
    Add, Entry, GrantOutcome, GrantWrite, WriteError, Written, grant_write,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::records::audit::{AuditRecord, Outcome, RecordTable};
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// One organization and workspace; `admin` grants, `person` and `agent` receive.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    person: Uuid,
    agent: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let (admin, person, agent) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'a', 'a', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'service', $3::text, $3::text), \
         ($1, $4, 'agent', $4::text, $4::text)",
    )
    .bind(org)
    .bind(admin)
    .bind(person)
    .bind(agent)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        admin,
        person,
        agent,
    })
}

const ACTOR: &str = r#"{"principal_id":"x"}"#;

fn call<'a>(
    w: &World,
    kind: Kind,
    object_id: &'a str,
    adds: &'a [Add],
    removes: &'a [Entry],
) -> GrantWrite<'a> {
    GrantWrite {
        org: w.org,
        workspace: w.ws,
        kind,
        object_id,
        object_wire: object_id,
        adds,
        removes,
        granted_by: w.admin,
        if_match: None,
        record: AuditRecord::new(
            Uuid::nil(),
            RecordTable::Workspace,
            "grant.create",
            Outcome::Allowed,
        ),
        actor: ACTOR,
    }
}

/// Adds that say nothing about the end.
fn adds<const N: usize>(entries: [Entry; N]) -> [Add; N] {
    entries.map(Add::from)
}

async fn tx(w: &World) -> Result<TenantTx, Box<dyn Error>> {
    Ok(w.db.store.workspace(w.org, w.ws).await?)
}

async fn write(w: &World, call: &GrantWrite<'_>) -> Result<Written, Box<dyn Error>> {
    let mut tx = tx(w).await?;
    let written = written(&mut tx, call).await?;
    tx.commit().await?;
    Ok(written)
}

/// The call's result in the caller's transaction; a stale one is an error.
async fn written(tx: &mut TenantTx, call: &GrantWrite<'_>) -> Result<Written, Box<dyn Error>> {
    match grant_write(tx, call).await? {
        GrantOutcome::Written(written) => Ok(written),
        GrantOutcome::Stale { expected, current } => {
            Err(format!("stale: sent {expected}, is {current}").into())
        }
    }
}

/// Counts of what the object's writes left: grant rows, its version, the permission version, records by action,
/// events by kind.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    rows: i64,
    version: Option<i64>,
    permission: Option<i64>,
    creates: i64,
    deletes: i64,
    changed: i64,
    revoked: i64,
}

async fn left(w: &World, object_id: &str) -> Result<Left, Box<dyn Error>> {
    let mut tx = tx(w).await?;
    let row: (i64, Option<i64>, Option<i64>, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT \
           (SELECT count(*) FROM grants WHERE object_id = $1), \
           (SELECT version FROM grant_versions WHERE object_id = $1), \
           (SELECT version FROM workspace_permission_versions), \
           (SELECT count(*) FROM audit_records WHERE action = 'grant.create' AND object_id = $1), \
           (SELECT count(*) FROM audit_records WHERE action = 'grant.delete' AND object_id = $1), \
           (SELECT count(*) FROM outbox WHERE type = 'grant.changed' AND data->>'object_id' = $1), \
           (SELECT count(*) FROM outbox WHERE type = 'grant.revoked' AND data->>'object_id' = $1)",
    )
    .bind(object_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(Left {
        rows: row.0,
        version: row.1,
        permission: row.2,
        creates: row.3,
        deletes: row.4,
        changed: row.5,
        revoked: row.6,
    })
}

#[tokio::test]
async fn a_change_raises_both_versions_and_writes_records_and_events() -> TestResult {
    let w = world().await?;
    let read = Entry {
        verb: Verb::Read,
        grantee: w.person,
    };
    let write_ = Entry {
        verb: Verb::Write,
        grantee: w.person,
    };
    let made = write(
        &w,
        &call(
            &w,
            Kind::Table,
            "t1",
            &[read.into(), write_.into(), read.into()],
            &[],
        ),
    )
    .await?;
    assert!(made.changed);
    assert_eq!((made.version, made.permission_version), (1, Some(1)));
    assert_eq!(made.added, vec![read, write_]);
    assert_eq!(
        left(&w, "t1").await?,
        Left {
            rows: 2,
            version: Some(1),
            permission: Some(1),
            creates: 2,
            deletes: 0,
            changed: 1,
            revoked: 0
        }
    );

    // The same add again and a remove of a row that does not exist: no change, nothing written.
    let manage = Entry {
        verb: Verb::Manage,
        grantee: w.person,
    };
    let same = write(&w, &call(&w, Kind::Table, "t1", &[read.into()], &[manage])).await?;
    assert!(!same.changed);
    assert_eq!((same.version, same.permission_version), (1, None));
    assert_eq!(left(&w, "t1").await?.creates, 2);
    assert_eq!(left(&w, "t1").await?.changed, 1);

    // A remove: one record and one `grant.revoked` per removed row, one `grant.changed`.
    let gone = write(&w, &call(&w, Kind::Table, "t1", &[], &[read, write_])).await?;
    assert_eq!((gone.version, gone.permission_version), (2, Some(2)));
    assert_eq!(gone.removed, vec![read, write_]);
    assert_eq!(
        left(&w, "t1").await?,
        Left {
            rows: 0,
            version: Some(2),
            permission: Some(2),
            creates: 2,
            deletes: 2,
            changed: 2,
            revoked: 2
        }
    );

    // The permission version is the workspace's: another object's change raises it again.
    let other = write(&w, &call(&w, Kind::Job, "j1", &[read.into()], &[])).await?;
    assert_eq!((other.version, other.permission_version), (1, Some(3)));
    Ok(())
}

#[tokio::test]
async fn the_records_and_events_name_the_row() -> TestResult {
    let w = world().await?;
    let create = Entry {
        verb: Verb::Create(Kind::Table),
        grantee: w.person,
    };
    write(&w, &call(&w, Kind::Schema, "s1", &[create.into()], &[])).await?;
    write(&w, &call(&w, Kind::Schema, "s1", &[], &[create])).await?;
    let mut tx = tx(&w).await?;
    let records: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT action, object_kind, privilege, details->>'grantee_id', details->>'kind' \
         FROM audit_records WHERE object_id = 's1' ORDER BY at",
    )
    .fetch_all(&mut *tx)
    .await?;
    let person = w.person.to_string();
    for (action, (got_action, kind, privilege, grantee, verb_kind)) in
        ["grant.create", "grant.delete"].into_iter().zip(&records)
    {
        assert_eq!(got_action, action);
        assert_eq!((kind.as_str(), privilege.as_str()), ("schema", "CREATE"));
        assert_eq!((grantee, verb_kind.as_deref()), (&person, Some("table")));
    }
    assert_eq!(records.len(), 2);
    let events: Vec<(String, String, Uuid, i64, Option<String>)> = sqlx::query_as(
        "SELECT type, subject_type, subject_id, seq, data->>'grantee_id' FROM outbox \
         WHERE data->>'object_id' = 's1' ORDER BY seq, type",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    assert_eq!(events.len(), 3, "{events:?}");
    let changed: Vec<_> = events.iter().filter(|e| e.0 == "grant.changed").collect();
    assert!(
        changed
            .iter()
            .all(|e| e.1 == "workspace_permissions" && e.2 == w.ws && e.4.is_none())
    );
    assert_eq!(changed.iter().map(|e| e.3).collect::<Vec<_>>(), vec![1, 2]);
    let revoked: Vec<_> = events.iter().filter(|e| e.0 == "grant.revoked").collect();
    assert_eq!(revoked.len(), 1);
    assert_eq!(
        (revoked[0].1.as_str(), revoked[0].3, revoked[0].4.as_ref()),
        ("grant", 1, Some(&person))
    );
    Ok(())
}

#[tokio::test]
async fn a_call_that_changes_nothing_leaves_the_lock_row_at_zero() -> TestResult {
    let w = world().await?;
    let read = Entry {
        verb: Verb::Read,
        grantee: w.person,
    };
    let none = write(&w, &call(&w, Kind::Table, "t0", &[], &[read])).await?;
    assert_eq!(
        (none.changed, none.version, none.permission_version),
        (false, 0, None)
    );
    assert_eq!(
        left(&w, "t0").await?,
        Left {
            rows: 0,
            version: Some(0),
            permission: None,
            creates: 0,
            deletes: 0,
            changed: 0,
            revoked: 0
        }
    );
    Ok(())
}

#[tokio::test]
async fn if_match_compares_after_the_lock() -> TestResult {
    let w = world().await?;
    let read = Entry {
        verb: Verb::Read,
        grantee: w.person,
    };
    write(&w, &call(&w, Kind::Table, "t2", &[read.into()], &[])).await?;
    let removes = [read];
    let mut stale = call(&w, Kind::Table, "t2", &[], &removes);
    stale.if_match = Some(0);
    let mut tx = tx(&w).await?;
    let refused = grant_write(&mut tx, &stale).await;
    assert!(
        matches!(
            refused,
            Ok(GrantOutcome::Stale {
                expected: 0,
                current: 1
            })
        ),
        "{refused:?}"
    );
    tx.rollback().await?;
    stale.if_match = Some(1);
    assert!(write(&w, &stale).await?.changed);
    assert_eq!(left(&w, "t2").await?.rows, 0);
    Ok(())
}

/// A catalog, a schema in it and a view in that, live.
async fn securables(w: &World) -> Result<[(Kind, Uuid, &'static str); 3], Box<dyn Error>> {
    let mut tx = tx(w).await?;
    let (catalog, schema, view) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(catalog)
    .bind(w.admin)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
         VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(schema)
    .bind(catalog)
    .bind(w.admin)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, $3, $4, 'view', 'relation', 'v', 'v', $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(view)
    .bind(schema)
    .bind(w.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok([
        (
            Kind::View,
            view,
            "UPDATE objects SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        ),
        (
            Kind::Schema,
            schema,
            "UPDATE schemas SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        ),
        (
            Kind::Catalog,
            catalog,
            "UPDATE catalogs SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        ),
    ])
}

/// `catalog.md` section 10: on a securable in the trash an add is refused, alone or with a remove, and writes
/// nothing; a remove is taken, with its record and event, so the `UNDROP` does not give the access back.
#[tokio::test]
async fn in_the_trash_an_add_is_refused_and_a_remove_is_taken() -> TestResult {
    let w = world().await?;
    let (manage, usage) = (
        Entry {
            verb: Verb::Manage,
            grantee: w.person,
        },
        Entry {
            verb: Verb::Use,
            grantee: w.person,
        },
    );
    for (kind, id, drop) in securables(&w).await? {
        let id_text = id.to_string();
        assert!(
            write(&w, &call(&w, kind, &id_text, &adds([manage]), &[]))
                .await?
                .changed
        );
        let mut dropping = tx(&w).await?;
        let dropped = sqlx::query(drop).bind(id).execute(&mut *dropping).await?;
        assert_eq!(dropped.rows_affected(), 1);
        dropping.commit().await?;
        let before = left(&w, &id_text).await?;

        for removes in [&[][..], &[manage][..]] {
            let mut tx = tx(&w).await?;
            let refused =
                grant_write(&mut tx, &call(&w, kind, &id_text, &adds([usage]), removes)).await;
            assert!(
                matches!(&refused, Err(WriteError::InTrash { kind: k, object_id }) if *k == kind && *object_id == id_text),
                "{refused:?}"
            );
            tx.commit().await?;
            assert_eq!(left(&w, &id_text).await?, before, "{kind:?}");
        }

        let written = write(&w, &call(&w, kind, &id_text, &[], &[manage])).await?;
        assert_eq!(written.removed, [manage], "{kind:?}");
        let after = left(&w, &id_text).await?;
        assert_eq!((after.rows, after.version), (0, Some(2)), "{kind:?}");
        assert_eq!(
            (after.deletes, after.revoked),
            (before.deletes + 1, before.revoked + 1),
            "{kind:?}"
        );
    }
    Ok(())
}

/// On a securable whose row is gone (purged, or deleted at the drop) an add and a remove are both refused and write
/// nothing, so no `grant_versions` row is left behind a purge.
#[tokio::test]
async fn on_a_securable_without_a_row_nothing_is_written() -> TestResult {
    let w = world().await?;
    let id_text = Uuid::new_v4().to_string();
    let read = [Entry {
        verb: Verb::Read,
        grantee: w.person,
    }];
    let add = adds(read);
    let before = left(&w, &id_text).await?;
    assert_eq!(before.version, None);
    for kind in [Kind::View, Kind::Schema, Kind::Catalog] {
        for (adds, removes) in [(&add[..], &[][..]), (&[][..], &read[..])] {
            let mut tx = tx(&w).await?;
            let refused = grant_write(&mut tx, &call(&w, kind, &id_text, adds, removes)).await;
            assert!(
                matches!(&refused, Err(WriteError::Gone { kind: k, object_id }) if *k == kind && *object_id == id_text),
                "{refused:?}"
            );
            tx.commit().await?;
            assert_eq!(left(&w, &id_text).await?, before, "{kind:?}");
        }
    }
    Ok(())
}

/// A foreign schema or table has no row: its grants are written while the catalog's row is there, and none after.
#[tokio::test]
async fn a_grant_on_a_foreign_path_stands_on_its_catalogs_row() -> TestResult {
    let w = world().await?;
    let catalog = Uuid::new_v4();
    let mut making = tx(&w).await?;
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, connection_id, owner_id, created_by) \
         VALUES ($1, $2, $3, 'f', 'f', 'foreign', $4, $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(catalog)
    .bind(Uuid::new_v4())
    .bind(w.admin)
    .execute(&mut *making)
    .await?;
    making.commit().await?;
    let read = [Entry {
        verb: Verb::Read,
        grantee: w.person,
    }];
    let paths = [
        (Kind::Schema, format!("{catalog}/Sales%2FEU")),
        (Kind::Table, format!("{catalog}/Sales%2FEU/orders")),
    ];
    for (kind, id) in &paths {
        assert!(
            write(&w, &call(&w, *kind, id, &adds(read), &[]))
                .await?
                .changed,
            "{id}"
        );
    }

    // A path its kind cannot have, and a path under a managed catalog.
    let mut making = tx(&w).await?;
    let managed = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
         VALUES ($1, $2, $3, 'm', 'm', 'managed', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(managed)
    .bind(w.admin)
    .execute(&mut *making)
    .await?;
    making.commit().await?;
    for (kind, id) in [
        (Kind::Schema, format!("{catalog}/s/t")),
        (Kind::Table, format!("{catalog}/s")),
        (Kind::View, format!("{catalog}/s/t")),
        (Kind::Schema, format!("{managed}/s")),
        (Kind::Table, format!("{managed}/s/t")),
        // No canonical path, so nothing to lock.
        (Kind::Schema, format!("{catalog}/")),
        (Kind::Table, format!("{catalog}/a/b/c")),
        (
            Kind::Schema,
            format!("{}/s", catalog.to_string().to_uppercase()),
        ),
    ] {
        let mut wrong = tx(&w).await?;
        let refused = grant_write(&mut wrong, &call(&w, kind, &id, &adds(read), &[])).await;
        assert!(
            matches!(&refused, Err(WriteError::Gone { .. })),
            "{id}: {refused:?}"
        );
        wrong.commit().await?;
    }

    let mut dropping = tx(&w).await?;
    sqlx::query("DELETE FROM catalogs WHERE id = $1")
        .bind(catalog)
        .execute(&mut *dropping)
        .await?;
    dropping.commit().await?;
    for (kind, id) in &paths {
        let mut late = tx(&w).await?;
        let refused = grant_write(&mut late, &call(&w, *kind, id, &adds(read), &[])).await;
        assert!(
            matches!(&refused, Err(WriteError::Gone { .. })),
            "{id}: {refused:?}"
        );
        late.commit().await?;
    }
    Ok(())
}

/// A drop waits for an add that has passed the trash check, so no grant lands on a row already in the trash; it
/// waits for a remove too, so a purge passes over the row while its `grant_versions` row is being written.
#[tokio::test]
async fn a_drop_waits_for_a_write_under_way() -> TestResult {
    let w = world().await?;
    let [(kind, id, drop), ..] = securables(&w).await?;
    let id_text = id.to_string();
    let read = [Entry {
        verb: Verb::Read,
        grantee: w.person,
    }];
    let add = adds(read);
    for (adds, removes) in [(&add[..], &[][..]), (&[][..], &read[..])] {
        let mut writing = tx(&w).await?;
        written(&mut writing, &call(&w, kind, &id_text, adds, removes)).await?;
        let mut dropping = tx(&w).await?;
        sqlx::query("SELECT set_config('lock_timeout', '200ms', true)")
            .execute(&mut *dropping)
            .await?;
        let blocked = sqlx::query(drop).bind(id).execute(&mut *dropping).await;
        let code = match &blocked {
            Err(sqlx::Error::Database(e)) => e.code().map(std::borrow::Cow::into_owned),
            _ => None,
        };
        assert_eq!(code.as_deref(), Some("55P03"), "{blocked:?}");
        dropping.rollback().await?;
        writing.commit().await?;
    }
    Ok(())
}

/// A tag resolved before its row changed: a value taken away since refuses an add on it and lets a removal through, a
/// change of the tag waits for a grant under way, and a tag deleted since refuses both.
#[tokio::test]
async fn a_grant_on_a_tag_changed_since_it_was_resolved_is_refused() -> TestResult {
    let w = world().await?;
    let tag = Uuid::new_v4();
    let mut making = tx(&w).await?;
    sqlx::query(
        "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, allowed_values, owner_id, created_by) \
         VALUES ($1, $2, $3, 'pii', 'pii', '{email,phone}', $4, $4)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(tag)
    .bind(w.admin)
    .execute(&mut *making)
    .await?;
    making.commit().await?;
    let whole = tag.to_string();
    let phone = format!("{tag}=phone");
    let email = format!("{tag}=email");
    let read = [Entry {
        verb: Verb::Read,
        grantee: w.person,
    }];
    let add = adds(read);
    let is_gone = |r: &Result<GrantOutcome, WriteError>| {
        matches!(
            r,
            Err(WriteError::Gone {
                kind: Kind::Tag,
                ..
            })
        )
    };

    let mut writing = tx(&w).await?;
    written(&mut writing, &call(&w, Kind::Tag, &phone, &add, &[])).await?;
    let mut changing = tx(&w).await?;
    sqlx::query("SELECT set_config('lock_timeout', '200ms', true)")
        .execute(&mut *changing)
        .await?;
    let blocked = sqlx::query("SELECT id FROM tags WHERE id = $1 FOR UPDATE")
        .bind(tag)
        .execute(&mut *changing)
        .await;
    let code = match &blocked {
        Err(sqlx::Error::Database(e)) => e.code().map(std::borrow::Cow::into_owned),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("55P03"), "{blocked:?}");
    changing.rollback().await?;
    writing.commit().await?;

    let mut changing = tx(&w).await?;
    sqlx::query("UPDATE tags SET allowed_values = '{email}' WHERE id = $1")
        .bind(tag)
        .execute(&mut *changing)
        .await?;
    changing.commit().await?;
    let mut late = tx(&w).await?;
    let refused = grant_write(&mut late, &call(&w, Kind::Tag, &phone, &add, &[])).await;
    assert!(is_gone(&refused), "{refused:?}");
    late.rollback().await?;
    let mut late = tx(&w).await?;
    written(&mut late, &call(&w, Kind::Tag, &phone, &[], &read)).await?;
    written(&mut late, &call(&w, Kind::Tag, &email, &add, &[])).await?;
    written(&mut late, &call(&w, Kind::Tag, &whole, &add, &[])).await?;
    late.commit().await?;
    assert_eq!(left(&w, &phone).await?.rows, 0);

    let mut deleting = tx(&w).await?;
    sqlx::query("DELETE FROM tags WHERE id = $1")
        .bind(tag)
        .execute(&mut *deleting)
        .await?;
    deleting.commit().await?;
    for object in [&whole, &email] {
        for (adds, removes) in [(&add[..], &[][..]), (&[][..], &read[..])] {
            let mut late = tx(&w).await?;
            let refused = grant_write(&mut late, &call(&w, Kind::Tag, object, adds, removes)).await;
            assert!(is_gone(&refused), "{object}: {refused:?}");
            late.rollback().await?;
        }
    }
    Ok(())
}

/// A secret's drop deletes its row and its grants at once: it waits for a grant under way, and one that comes after it
/// is refused, so no `grants` row is left on a secret that is gone.
#[tokio::test]
async fn a_secrets_drop_waits_for_a_grant_and_then_refuses_it() -> TestResult {
    let w = world().await?;
    let [_, (_, schema, _), _] = securables(&w).await?;
    let secret = Uuid::new_v4();
    let mut making = tx(&w).await?;
    sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by) \
         VALUES ($1, $2, $3, $4, 'secret', 'secret', 'k', 'k', $5, $5)",
    )
    .bind(w.org)
    .bind(w.ws)
    .bind(secret)
    .bind(schema)
    .bind(w.admin)
    .execute(&mut *making)
    .await?;
    making.commit().await?;
    let id_text = secret.to_string();
    let read = [Entry {
        verb: Verb::Read,
        grantee: w.person,
    }];
    let add = adds(read);

    let mut writing = tx(&w).await?;
    written(&mut writing, &call(&w, Kind::Secret, &id_text, &add, &[])).await?;
    let mut dropping = tx(&w).await?;
    sqlx::query("SELECT set_config('lock_timeout', '200ms', true)")
        .execute(&mut *dropping)
        .await?;
    let blocked = sqlx::query("SELECT id FROM objects WHERE id = $1 FOR UPDATE")
        .bind(secret)
        .execute(&mut *dropping)
        .await;
    let code = match &blocked {
        Err(sqlx::Error::Database(e)) => e.code().map(std::borrow::Cow::into_owned),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("55P03"), "{blocked:?}");
    dropping.rollback().await?;
    writing.commit().await?;

    let mut dropping = tx(&w).await?;
    sqlx::query("SELECT id FROM objects WHERE id = $1 FOR UPDATE")
        .bind(secret)
        .execute(&mut *dropping)
        .await?;
    purge_grants(&mut dropping, w.org, w.ws, secret).await?;
    sqlx::query("DELETE FROM objects WHERE id = $1")
        .bind(secret)
        .execute(&mut *dropping)
        .await?;
    dropping.commit().await?;
    let mut late = tx(&w).await?;
    let refused = grant_write(&mut late, &call(&w, Kind::Secret, &id_text, &add, &[])).await;
    assert!(
        matches!(
            &refused,
            Err(WriteError::Gone {
                kind: Kind::Secret,
                ..
            })
        ),
        "{refused:?}"
    );
    late.commit().await?;
    let after = left(&w, &id_text).await?;
    assert_eq!((after.rows, after.version), (0, None));
    Ok(())
}

#[tokio::test]
async fn a_bad_call_writes_nothing() -> TestResult {
    let w = world().await?;
    let read = Entry {
        verb: Verb::Read,
        grantee: w.person,
    };
    let mut tx = tx(&w).await?;
    let both = grant_write(
        &mut tx,
        &call(&w, Kind::Table, "t3", &[read.into()], &[read]),
    )
    .await;
    assert!(
        matches!(both, Err(WriteError::Both(e)) if e == read),
        "{both:?}"
    );
    let nobody = Entry {
        verb: Verb::Read,
        grantee: Uuid::new_v4(),
    };
    let missing = grant_write(&mut tx, &call(&w, Kind::Table, "t3", &[], &[nobody])).await;
    assert!(
        matches!(missing, Err(WriteError::NoGrantee(id)) if id == nobody.grantee),
        "{missing:?}"
    );
    tx.commit().await?;
    assert_eq!(left(&w, "t3").await?.version, None);
    Ok(())
}

/// Every verb a row can hold: the plain ones and `CREATE` of each kind.
fn verbs() -> Vec<Verb> {
    let mut verbs = vec![
        Verb::Use,
        Verb::Read,
        Verb::Write,
        Verb::Run,
        Verb::RunCode,
        Verb::Manage,
    ];
    verbs.extend(Kind::ALL.into_iter().map(Verb::Create));
    verbs
}

/// Rule 8's table, without the database: of every verb and kind, an agent is kept from exactly MANAGE, WRITE
/// and every CREATE on every kind, and READ on the secret.
#[test]
fn rule_8_keeps_from_an_agent_exactly_manage_write_create_and_the_secrets_read() {
    let mut refused = Vec::new();
    for kind in Kind::ALL {
        for verb in verbs() {
            if never_an_agents(verb, kind) {
                refused.push((verb, kind));
            }
        }
    }
    let mut expected: Vec<(Verb, Kind)> = Vec::new();
    for kind in Kind::ALL {
        for verb in verbs() {
            let kept = verb == Verb::Manage
                || verb == Verb::Write
                || matches!(verb, Verb::Create(_))
                || (verb == Verb::Read && kind == Kind::Secret);
            if kept {
                expected.push((verb, kind));
            }
        }
    }
    assert_eq!(refused, expected);
    assert_eq!(refused.len(), (2 + Kind::ALL.len()) * Kind::ALL.len() + 1);
}

/// Rule 8 at grant time (X6 / AM-T6): `grant_write` refuses an agent every pair `never_an_agents` names (each
/// refused before any write, so the whole table is cheap), grants it an allowed verb, and never refuses a person
/// (one call per verb).
#[tokio::test]
async fn an_agent_is_never_granted_what_rule_8_keeps_from_it() -> TestResult {
    let w = world().await?;
    let mut grants = tx(&w).await?;
    let mut refused = 0;
    for kind in Kind::ALL {
        for verb in verbs().into_iter().filter(|v| never_an_agents(*v, kind)) {
            let agent = adds([Entry {
                verb,
                grantee: w.agent,
            }]);
            let got = grant_write(&mut grants, &call(&w, kind, "x", &agent, &[])).await;
            refused += 1;
            assert!(
                matches!(got, Err(WriteError::Agent { grantee, verb: v, kind: k }) if grantee == w.agent && v == verb && k == kind),
                "{verb:?} on {kind:?}: {got:?}"
            );
        }
    }
    // MANAGE, WRITE and each CREATE on every kind, READ on the secret.
    assert_eq!(refused, (2 + Kind::ALL.len()) * Kind::ALL.len() + 1);
    // An allowed verb of an agent is granted: READ on a table, USE on the secret.
    for (verb, kind) in [(Verb::Read, Kind::Table), (Verb::Use, Kind::Secret)] {
        let agent = adds([Entry {
            verb,
            grantee: w.agent,
        }]);
        assert!(
            written(&mut grants, &call(&w, kind, "x", &agent, &[]))
                .await?
                .changed,
            "{verb:?} on {kind:?}"
        );
    }
    // A person is refused no verb, rule 8's ones included (READ on the secret too).
    for verb in verbs() {
        let person = adds([Entry {
            verb,
            grantee: w.person,
        }]);
        assert!(
            written(&mut grants, &call(&w, Kind::Table, "x", &person, &[]))
                .await?
                .changed,
            "{verb:?}"
        );
    }
    let secret_read = adds([Entry {
        verb: Verb::Read,
        grantee: w.person,
    }]);
    assert!(
        written(&mut grants, &call(&w, Kind::Secret, "x", &secret_read, &[]))
            .await?
            .changed
    );
    grants.rollback().await?;

    // A refusal among allowed adds refuses the whole call; removing an agent's row is always allowed.
    let mixed = adds([
        Entry {
            verb: Verb::Read,
            grantee: w.person,
        },
        Entry {
            verb: Verb::Manage,
            grantee: w.agent,
        },
    ]);
    let mut tx = tx(&w).await?;
    assert!(
        grant_write(&mut tx, &call(&w, Kind::Table, "t4", &mixed, &[]))
            .await
            .is_err()
    );
    let remove = [Entry {
        verb: Verb::Manage,
        grantee: w.agent,
    }];
    assert!(
        !written(&mut tx, &call(&w, Kind::Table, "t4", &[], &remove))
            .await?
            .changed
    );
    tx.commit().await?;
    assert_eq!(left(&w, "t4").await?.rows, 0);
    Ok(())
}

/// Two writers of one object: the second waits on the lock row and reads the first's rows after its commit, so
/// its add of the same row is no change and the version is raised once.
#[tokio::test]
async fn the_second_writer_waits_and_reads_the_first_writers_rows() -> TestResult {
    let w = world().await?;
    let read = adds([Entry {
        verb: Verb::Read,
        grantee: w.person,
    }]);
    let mut first = tx(&w).await?;
    assert!(
        written(&mut first, &call(&w, Kind::Table, "t5", &read, &[]))
            .await?
            .changed
    );

    let store = w.db.store.clone();
    let (org, ws, admin, person) = (w.org, w.ws, w.admin, w.person);
    let second = tokio::spawn(async move {
        let read = adds([Entry {
            verb: Verb::Read,
            grantee: person,
        }]);
        let mut tx = store.workspace(org, ws).await?;
        let call = GrantWrite {
            org,
            workspace: ws,
            kind: Kind::Table,
            object_id: "t5",
            object_wire: "t5",
            adds: &read,
            removes: &[],
            granted_by: admin,
            if_match: None,
            record: AuditRecord::new(
                Uuid::nil(),
                RecordTable::Workspace,
                "grant.create",
                Outcome::Allowed,
            ),
            actor: ACTOR,
        };
        let GrantOutcome::Written(written) = grant_write(&mut tx, &call).await? else {
            return Err("stale without an If-Match".into());
        };
        tx.commit().await?;
        Ok::<_, Box<dyn Error + Send + Sync>>(written)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second writer did not wait on the lock row"
    );
    first.commit().await?;
    let written = second.await?.map_err(|e| e.to_string())?;
    assert_eq!((written.changed, written.version), (false, 1));
    assert_eq!(left(&w, "t5").await?.rows, 1);
    Ok(())
}

/// `(person, workspace, kind, subject kind, subject id)` of every notice of the organization.
type Told = Vec<(Uuid, Option<Uuid>, String, String, String)>;

async fn told(w: &World) -> Result<Told, Box<dyn Error>> {
    let mut tx = w.db.store.organization(w.org).await?;
    let rows = sqlx::query_as(
        "SELECT principal_id, workspace_id, kind, subject_kind, subject_id FROM notices \
         ORDER BY created_at, principal_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows)
}

/// A person or a team `name`; a member of the workspace if `member`.
async fn principal(
    w: &World,
    kind: &str,
    name: &str,
    member: bool,
) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = tx(w).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         SELECT $1, $2, $3, $4, $4, e, e \
         FROM (SELECT CASE WHEN $3 = 'person' THEN $4 || '@example.com' END AS e) AS email",
    )
    .bind(w.org)
    .bind(id)
    .bind(kind)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    if member {
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(w.org)
        .bind(w.ws)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(id)
}

#[tokio::test]
async fn a_share_tells_the_people_it_reaches_in_the_workspace() -> TestResult {
    let mut w = world().await?;
    let asha = principal(&w, "person", "asha", true).await?;
    let ben = principal(&w, "person", "ben", true).await?;
    let outside = principal(&w, "person", "outside", false).await?;
    // The granter is in the team: nobody is told of their own share.
    w.admin = principal(&w, "person", "granter", true).await?;
    let team = principal(&w, "team", "data", true).await?;
    let mut org = w.db.store.organization(w.org).await?;
    for member in [asha, ben, outside, w.admin] {
        sqlx::query("INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)")
            .bind(w.org)
            .bind(team)
            .bind(member)
            .execute(&mut *org)
            .await?;
    }
    org.commit().await?;
    let entry = |verb, grantee| Entry { verb, grantee };
    let share = |person, object: &str| {
        let (kind, subject) = ("share.received".to_owned(), "table".to_owned());
        (person, Some(w.ws), kind, subject, object.to_owned())
    };

    // Two verbs at once are one share.
    let two = adds([entry(Verb::Read, asha), entry(Verb::Write, asha)]);
    let mut named = call(&w, Kind::Table, "t1", &two, &[]);
    named.object_wire = "tbl_1";
    write(&w, &named).await?;
    let mut want = vec![share(asha, "tbl_1")];
    assert_eq!(told(&w).await?, want);

    // Nothing for a call that changes nothing, a remove, a grantee outside the workspace, or no person.
    write(&w, &named).await?;
    write(
        &w,
        &call(&w, Kind::Table, "t1", &[], &[entry(Verb::Write, asha)]),
    )
    .await?;
    let nobody = adds([outside, w.person, w.agent, w.admin].map(|to| entry(Verb::Read, to)));
    write(&w, &call(&w, Kind::Table, "t2", &nobody, &[])).await?;
    assert_eq!(told(&w).await?, want);

    // A team's share reaches its members, and once each if they are named too.
    let both = adds([entry(Verb::Read, team), entry(Verb::Read, asha)]);
    write(&w, &call(&w, Kind::Table, "t3", &both, &[])).await?;
    let mut members = [asha, ben];
    members.sort_unstable();
    want.extend(members.map(|person| share(person, "t3")));
    assert_eq!(told(&w).await?, want);

    // The caller's transaction takes the notice with it.
    let mut tx = tx(&w).await?;
    let gone = adds([entry(Verb::Read, ben)]);
    assert!(
        written(&mut tx, &call(&w, Kind::Table, "t4", &gone, &[]))
            .await?
            .changed
    );
    tx.rollback().await?;
    assert_eq!(told(&w).await?, want);
    Ok(())
}
