// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A right given or taken away counts for the next statement, although the engine keeps the tables it resolved for a
//! principal for a while: the statement's session carries a mark of its principal's rights
//! ([`krishiv_platform_store::rights_session`]).

use krishiv_platform_access::decision::{Kind, Verb};
use krishiv_platform_access::write::{Add, Entry, GrantOutcome, GrantWrite, grant_write};
use krishiv_platform_store::records::audit::{AuditRecord, Outcome as Recorded, RecordTable};
use krishiv_platform_store::rights_session;

use super::*;

const READ_T: &str = "SELECT count(*) FROM lab.n.t";

/// The end of `text` as `principal` in a session as the statement route opens it.
async fn statement(lab: &Lab, principal: Uuid, text: &str) -> Result<Outcome, Box<dyn Error>> {
    let session = rights_session::new(&lab.db.store, lab.org, lab.ws, principal).await?;
    statement_in(lab, session, principal, text).await
}

/// The end of `text` as `principal` in session `session_id`.
async fn statement_in(
    lab: &Lab,
    session_id: Uuid,
    principal: Uuid,
    text: &str,
) -> Result<Outcome, Box<dyn Error>> {
    let submission = Submission {
        target: Target {
            member_id: lab.member,
            address: lab.server.address.to_string(),
            principal,
            session_id,
            operation_id: Uuid::new_v4(),
            mode: SessionMode::Read,
            engine_handle: None,
            act_as: None,
        },
        text: text.to_owned(),
        catalog: None,
        schema: None,
        parameters: Default::default(),
        trace: None,
    };
    submit(&lab.authority, &lab.server, &submission).await
}

/// Gives `grantee` `READ` on the table `t`, or takes it away, as the grant route does ([`grant_write`]).
pub(super) async fn read_on_t(lab: &Lab, grantee: Uuid, given: bool) -> TestResult {
    let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
    let table: Uuid =
        sqlx::query_scalar("SELECT id FROM objects WHERE workspace_id = $1 AND name = 't'")
            .bind(lab.ws)
            .fetch_one(&mut *tx)
            .await?;
    let table = table.to_string();
    let entry = Entry {
        verb: Verb::Read,
        grantee,
    };
    let (adds, removes) = if given {
        (vec![Add::from(entry)], vec![])
    } else {
        (vec![], vec![entry])
    };
    let done = grant_write(
        &mut tx,
        &GrantWrite {
            org: lab.org,
            workspace: lab.ws,
            kind: Kind::Table,
            object_id: &table,
            object_wire: &table,
            adds: &adds,
            removes: &removes,
            granted_by: lab.asha,
            if_match: None,
            record: AuditRecord::new(
                Uuid::nil(),
                RecordTable::Workspace,
                "grant.create",
                Recorded::Allowed,
            ),
            actor: "{}",
        },
    )
    .await?;
    assert!(
        matches!(&done, GrantOutcome::Written(w) if w.changed),
        "{done:?}"
    );
    tx.commit().await?;
    Ok(())
}

/// A lab with the table `lab.n.t`, and ben, who may use the catalog and the schema and not read the table.
async fn lab_and_ben() -> Result<(Lab, Uuid), Box<dyn Error>> {
    let lab = Lab::new(&["lab"], false).await?;
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "a", "required": false, "type": "long"}]}}),
    )
    .await?;
    let ben = lab.person("ben").await?;
    lab.grant(ben, "USE", "catalog", "lab").await?;
    lab.grant(ben, "USE", "schema", "n").await?;
    Ok((lab, ben))
}

#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_right_taken_away_is_gone_from_the_next_statement() -> TestResult {
    let (lab, ben) = lab_and_ben().await?;

    // Each right in turn is given, used twice (the second time from what the engine kept) and taken away.
    for round in 0..2 {
        let end = statement(&lab, ben, READ_T).await?;
        let Outcome::Refused(without) = end else {
            return Err(format!("round {round}, before the grant: {end:?}\n{}", lab.log()).into());
        };
        read_on_t(&lab, ben, true).await?;
        for _ in 0..2 {
            let end = statement(&lab, ben, READ_T).await?;
            assert!(
                matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
                "round {round}, with the grant: {end:?}\n{}",
                lab.log()
            );
        }
        read_on_t(&lab, ben, false).await?;
        let end = statement(&lab, ben, READ_T).await?;
        // The refusal of one who never had the right, not another fault.
        assert!(
            matches!(&end, Outcome::Refused(gone) if gone.class == without.class),
            "round {round}, after the revoke: {end:?}, and before the grant: {without:?}\n{}",
            lab.log()
        );
    }
    // Asha's own rights did not change with ben's.
    let end = statement(&lab, lab.asha, READ_T).await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        lab.log()
    );
    Ok(())
}

/// Why the mark is there: in a session without one, the engine answers from the table it kept for the principal. If
/// this fails because the statement is refused, the engine asks the catalog each time, and the mark can go.
#[tokio::test]
#[ignore = "needs a krishiv binary (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn without_the_mark_the_engine_answers_from_what_it_kept() -> TestResult {
    let (lab, ben) = lab_and_ben().await?;
    read_on_t(&lab, ben, true).await?;
    for given in [true, false] {
        if !given {
            read_on_t(&lab, ben, false).await?;
        }
        let end = statement_in(&lab, Uuid::new_v4(), ben, READ_T).await?;
        assert!(
            matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
            "given: {given}: {end:?}\n{}",
            lab.log()
        );
    }
    Ok(())
}
