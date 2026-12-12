// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The one record an action writes (AU-T4b): `records::audit::write_record` in the caller's
//! transaction, under its tenancy settings.

use std::error::Error;
use std::net::IpAddr;

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::{
    ActorKind, AuditRecord, Change, Client, Object, Outcome, Party, PrincipalKind, RecordTable,
    SECRET_CHANGED, Source, write_cross_org_record, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_testkit::TestDb;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

/// An organization with one workspace.
async fn tenant(db: &TestDb) -> Result<(Uuid, Uuid), Box<dyn Error>> {
    let org = Uuid::new_v4();
    let ws = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let label = format!("w{}", ws.simple());
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, $3, $3, $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((org, ws))
}

async fn count(admin: &mut PgConnection, table: &str, id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {table} WHERE id = $1"
    )))
    .bind(id)
    .fetch_one(admin)
    .await
}

#[tokio::test]
async fn a_workspace_record_carries_every_field_and_the_transactions_tenancy() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db).await?;
    let changes = [
        Change {
            field: "schedule",
            before: Some("hourly"),
            after: Some("daily"),
            secret: false,
        },
        Change {
            field: "password",
            before: Some("hunter2"),
            after: Some("hunter3"),
            secret: true,
        },
        Change {
            field: "owner",
            before: None,
            after: Some("p_2"),
            secret: false,
        },
    ];
    let details = [("method", "password"), ("retries", "2")];
    let id = Uuid::new_v4();
    let mut record = AuditRecord::new(id, RecordTable::Workspace, "job.update", Outcome::Allowed);
    record.principal = Some(Party {
        id: "p_1",
        name: Some("Ada"),
        kind: PrincipalKind::Person,
    });
    record.actor = Some(Party {
        id: "a_1",
        name: None,
        kind: ActorKind::Agent,
    });
    record.token_id = Some("tok_1");
    record.on_behalf_of = Some("p_1");
    record.client_ip = Some("::ffff:10.1.2.3".parse::<IpAddr>()?);
    record.user_agent = Some("krishiv-cli/0.3");
    record.client = Some(Client::Cli);
    record.object = Some(Object {
        kind: "job",
        id: Some("job_1"),
        name: Some("nightly"),
    });
    record.privilege = Some("MANAGE");
    record.changes = &changes;
    record.details = &details;
    record.support_id = Some("sup_1");
    record.trace_id = Some("0af7651916cd43dd8448eb211c80319c");
    record.compute_id = Some("cmp_1");
    record.session_id = Some("ses_1");
    record.query_id = Some("q_1");

    let mut tx = db.store.workspace(org, ws).await?;
    let written = write_record(&mut tx, &record).await?;
    tx.commit().await?;
    assert_eq!(written.id, id);

    let mut admin = db.connect_admin().await?;
    #[expect(clippy::type_complexity, reason = "one row of a test read")]
    let row: (
        Uuid,
        Uuid,
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT org_id, workspace_id, (extract(epoch FROM at) * 1000000)::bigint, source, principal_kind, \
                actor_kind, host(client_ip), client, object_name, chain::text, changes::text, details::text, outcome \
         FROM audit_records WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!((row.0, row.1), (org, ws));
    assert_eq!(row.2, written.at.as_microsecond());
    assert_eq!(row.3, "platform");
    assert_eq!(row.4.as_deref(), Some("person"));
    assert_eq!(row.5.as_deref(), Some("agent"));
    assert_eq!(
        row.6.as_deref(),
        Some("10.1.2.3"),
        "a mapped address is written as IPv4"
    );
    assert_eq!(row.7.as_deref(), Some("cli"));
    assert_eq!(row.8.as_deref(), Some("nightly"));
    assert_eq!(row.9, None);
    assert_eq!(
        row.10,
        format!(
            r#"[{{"after": "daily", "field": "schedule", "before": "hourly"}}, {{"after": "{SECRET_CHANGED}", "field": "password", "before": "{SECRET_CHANGED}"}}, {{"after": "p_2", "field": "owner", "before": null}}]"#
        )
    );
    assert_eq!(row.11, r#"{"method": "password", "retries": "2"}"#);
    assert_eq!(row.12, "allowed");
    let text: String =
        sqlx::query_scalar("SELECT row_to_json(r)::text FROM audit_records r WHERE id = $1")
            .bind(id)
            .fetch_one(&mut admin)
            .await?;
    assert!(
        !text.contains("hunter"),
        "a secret value was written: {text}"
    );
    Ok(())
}

#[tokio::test]
async fn an_organization_record_is_written_from_a_root_or_a_workspace_transaction() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db).await?;
    let mut admin = db.connect_admin().await?;
    let from_root = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    let mut record = AuditRecord::new(
        from_root,
        RecordTable::Organization,
        "member.invite",
        Outcome::Failed {
            reason_class: "ALREADY_EXISTS",
        },
    );
    record.object = Some(Object {
        kind: "member",
        id: None,
        name: None,
    });
    write_record(&mut tx, &record).await?;
    tx.commit().await?;

    let from_workspace = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    let record = AuditRecord::new(
        from_workspace,
        RecordTable::Organization,
        "session.sign_in",
        Outcome::Denied {
            chain: None,
            reason_class: Some("bad_credentials"),
        },
    );
    write_record(&mut tx, &record).await?;
    tx.commit().await?;

    let rows: Vec<(Uuid, Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT id, org_id, outcome, reason_class FROM org_audit_records WHERE id IN ($1, $2) ORDER BY outcome",
    )
    .bind(from_root)
    .bind(from_workspace)
    .fetch_all(&mut admin)
    .await?;
    assert_eq!(
        rows,
        [
            (
                from_workspace,
                org,
                "denied".to_owned(),
                Some("bad_credentials".to_owned())
            ),
            (
                from_root,
                org,
                "failed".to_owned(),
                Some("ALREADY_EXISTS".to_owned())
            ),
        ]
    );
    assert_eq!(count(&mut admin, "audit_records", from_root).await?, 0);
    Ok(())
}

#[tokio::test]
async fn the_cross_organization_role_writes_an_organization_record_of_the_named_organization()
-> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = tenant(&db).await?;
    let (other, _) = tenant(&db).await?;
    let mut admin = db.connect_admin().await?;
    let id = Uuid::new_v4();
    let org_text = org.to_string();
    let details = [("link", "recover")];
    let mut record = AuditRecord::new(
        id,
        RecordTable::Organization,
        "organization.recover",
        Outcome::Allowed,
    );
    record.object = Some(Object {
        kind: "organization",
        id: Some(&org_text),
        name: None,
    });
    record.details = &details;
    let mut tx = db.store.cross_organization().await?;
    let recorded = write_cross_org_record(&mut tx, org, &record).await?;
    assert_eq!(recorded.id, id);
    tx.commit().await?;

    let row: (Uuid, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT org_id, action, object_id, details->>'link' FROM org_audit_records WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(
        row,
        (
            org,
            "organization.recover".to_owned(),
            Some(org_text.clone()),
            Some("recover".to_owned())
        )
    );
    let seen_by_other: i64 = {
        let mut tx = db.store.organization(other).await?;
        sqlx::query_scalar("SELECT count(*) FROM org_audit_records WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
    };
    assert_eq!(seen_by_other, 0);

    // A workspace record and a bad action are refused before any write, and the transaction stays usable;
    // a rolled-back record leaves nothing.
    let mut tx = db.store.cross_organization().await?;
    let workspace = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.create",
        Outcome::Allowed,
    );
    assert!(matches!(
        write_cross_org_record(&mut tx, org, &workspace).await,
        Err(StoreError::Refused(_))
    ));
    let bad = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        "Recover",
        Outcome::Allowed,
    );
    assert!(matches!(
        write_cross_org_record(&mut tx, org, &bad).await,
        Err(StoreError::Refused(_))
    ));
    let rolled_back = Uuid::new_v4();
    let record = AuditRecord::new(
        rolled_back,
        RecordTable::Organization,
        "organization.recover",
        Outcome::Allowed,
    );
    write_cross_org_record(&mut tx, org, &record).await?;
    tx.rollback().await?;
    assert_eq!(
        count(&mut admin, "org_audit_records", rolled_back).await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn an_engine_denial_with_its_chain_is_an_organization_record() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = tenant(&db).await?;
    let id = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    let mut record = AuditRecord::new(
        id,
        RecordTable::Organization,
        "catalog.use",
        Outcome::Denied {
            chain: Some(r#"[{"grant": "none"}]"#),
            reason_class: Some("PERMISSION_DENIED"),
        },
    );
    record.source = Source::Engine;
    record.client = Some(Client::Engine);
    write_record(&mut tx, &record).await?;
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT source, client, outcome, chain::text FROM org_audit_records WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(row.0, "engine");
    assert_eq!(row.1, "engine");
    assert_eq!(row.2, "denied");
    assert_eq!(row.3, r#"[{"grant": "none"}]"#);
    Ok(())
}

#[tokio::test]
async fn a_workspace_record_in_a_root_transaction_is_refused() -> TestResult {
    let db = TestDb::new().await?;
    let (org, _) = tenant(&db).await?;
    let id = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    let record = AuditRecord::new(id, RecordTable::Workspace, "job.create", Outcome::Allowed);
    let refused = write_record(&mut tx, &record).await;
    assert!(
        matches!(refused, Err(StoreError::Refused(ref m)) if m.contains("workspace transaction")),
        "{refused:?}"
    );
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    assert_eq!(count(&mut admin, "audit_records", id).await?, 0);
    Ok(())
}

#[tokio::test]
async fn the_record_rolls_back_with_its_transaction() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db).await?;
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    write_record(
        &mut tx,
        &AuditRecord::new(id, RecordTable::Workspace, "job.delete", Outcome::Allowed),
    )
    .await?;
    tx.rollback().await?;
    let mut admin = db.connect_admin().await?;
    assert_eq!(count(&mut admin, "audit_records", id).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_denial_writes_the_record_its_count_allowed() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db).await?;
    let id = Uuid::new_v4();
    let mut tx = db.store.workspace(org, ws).await?;
    let denial = Denial::Data {
        principal_id: "p_1",
        action: "table.select",
        object_id: "tbl_1",
        reason_class: "PERMISSION_DENIED",
    };
    // The caller's minute (`platformd`'s clock); a fixed one, as no sweep runs here.
    let minute = Timestamp::from_second(1_800_000_000 / 60 * 60)?;
    assert_eq!(
        count_denial(&mut tx, &denial, minute, id).await?,
        Verdict::Write
    );
    let mut record = AuditRecord::new(
        id,
        RecordTable::Workspace,
        "table.select",
        Outcome::Denied {
            chain: Some(r#"[{"grant": "none", "on": "tbl_1"}]"#),
            reason_class: Some("PERMISSION_DENIED"),
        },
    );
    record.principal = Some(Party {
        id: "p_1",
        name: None,
        kind: PrincipalKind::Service,
    });
    record.object = Some(Object {
        kind: "table",
        id: Some("tbl_1"),
        name: None,
    });
    write_record(&mut tx, &record).await?;
    tx.commit().await?;
    let mut admin = db.connect_admin().await?;
    let (chain, last): (String, Uuid) = sqlx::query_as(
        "SELECT r.chain::text, c.last_record_id FROM audit_records r \
         JOIN audit_denial_counts c ON c.workspace_id = r.workspace_id AND c.key_level = 'identical' \
         WHERE r.id = $1",
    )
    .bind(id)
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(chain, r#"[{"on": "tbl_1", "grant": "none"}]"#);
    assert_eq!(last, id);
    Ok(())
}

#[tokio::test]
async fn bad_input_is_refused_before_the_database() -> TestResult {
    let db = TestDb::new().await?;
    let (org, ws) = tenant(&db).await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for (action, outcome) in [
        ("job.created!", Outcome::Allowed),
        ("job", Outcome::Allowed),
        ("job.create", Outcome::Failed { reason_class: "" }),
    ] {
        let record = AuditRecord::new(Uuid::new_v4(), RecordTable::Workspace, action, outcome);
        let refused = write_record(&mut tx, &record).await;
        assert!(
            matches!(refused, Err(StoreError::Refused(_))),
            "{action}: {refused:?}"
        );
    }
    // A key given twice would keep only its last value.
    let details = [("method", "password"), ("method", "passkey")];
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.create",
        Outcome::Allowed,
    );
    record.details = &details;
    let refused = write_record(&mut tx, &record).await;
    assert!(
        matches!(refused, Err(StoreError::Refused(ref m)) if m.contains("`method` is given twice")),
        "{refused:?}"
    );
    // A chain that is not JSON is the database's refusal (invalid text representation).
    let record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Workspace,
        "job.create",
        Outcome::Denied {
            chain: Some("not json"),
            reason_class: None,
        },
    );
    match write_record(&mut tx, &record).await {
        Err(StoreError::Database(sqlx::Error::Database(e))) => {
            assert_eq!(e.code().as_deref(), Some("22P02"));
        }
        other => return Err(format!("expected 22P02, got {other:?}").into()),
    }
    Ok(())
}
