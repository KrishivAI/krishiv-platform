// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store read and `decide_many` (ID1-6 part 2) against a real database: teams, roles bound to a team, grant
//! rows of the principal and its teams only, of this workspace only, a deleted workspace, an absent principal.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::decision::{How, Kind, Node, Outcome, Role, State, Verb};
use krishiv_platform_access::read::{decide_many, lock_principal, read, read_workspace};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::outbox::Event;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

async fn exec(
    db: &TestDb,
    org: Uuid,
    ws: Option<Uuid>,
    sql: &'static str,
    binds: &[Uuid],
) -> TestResult {
    let mut tx = match ws {
        Some(ws) => db.store.workspace(org, ws).await?,
        None => db.store.organization(org).await?,
    };
    let mut query = sqlx::query(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// One organization, two workspaces, principal `me` in team `team` (bound `viewer` in `ws`), and `other`.
struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    other_ws: Uuid,
    me: Uuid,
    team: Uuid,
    other: Uuid,
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let (org, ws, other_ws) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let label = format!("l{}", org.simple());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    for (id, name) in [(ws, "a"), (other_ws, "b")] {
        let label = format!("{label}{name}");
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $4, 'local')",
        )
        .bind(org)
        .bind(id)
        .bind(name)
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let (me, team, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    exec(
        &db,
        org,
        None,
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES \
         ($1, $2, 'service', $2::text, $2::text), ($1, $3, 'team', $3::text, $3::text), \
         ($1, $4, 'service', $4::text, $4::text)",
        &[org, me, team, other],
    )
    .await?;
    exec(
        &db,
        org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[org, team, me],
    )
    .await?;
    exec(
        &db,
        org,
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
         VALUES ($1, $2, $3, 'viewer', $3)",
        &[org, ws, team],
    )
    .await?;
    Ok(World {
        db,
        org,
        ws,
        other_ws,
        me,
        team,
        other,
    })
}

/// A grant row in `ws` of `verb` on `(kind, object)` to `grantee`.
async fn grant(w: &World, ws: Uuid, sql: &'static str, object: Uuid, grantee: Uuid) -> TestResult {
    exec(&w.db, w.org, Some(ws), sql, &[w.org, ws, object, grantee]).await
}

const USE_SCHEMA: &str = "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
     VALUES ($1, $2, gen_random_uuid(), 'schema', $3::text, 'USE', '', $4, $4)";
const READ_TABLE: &str = "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
     VALUES ($1, $2, gen_random_uuid(), 'table', $3::text, 'READ', '', $4, $4)";
const DROP_TABLE: &str = "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
     VALUES ($1, $2, gen_random_uuid(), 'table', $3::text, 'DROP', '', $4, $4)";

fn node(kind: Kind, id: Uuid) -> Node {
    Node {
        kind,
        id: id.to_string(),
        owner: None,
    }
}

#[tokio::test]
async fn reads_the_principal_its_teams_and_their_rows_in_this_workspace_only() -> TestResult {
    let w = world().await?;
    let (catalog, schema, table, other_table) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    grant(&w, w.ws, USE_SCHEMA, schema, w.me).await?;
    grant(&w, w.ws, READ_TABLE, table, w.team).await?;
    // Not read: another principal's row, and the same object id in another workspace.
    grant(&w, w.ws, READ_TABLE, other_table, w.other).await?;
    grant(&w, w.other_ws, READ_TABLE, other_table, w.me).await?;

    let base = [
        node(Kind::Workspace, w.ws),
        node(Kind::Catalog, catalog),
        node(Kind::Schema, schema),
    ];
    let mut first = base.to_vec();
    first.push(node(Kind::Table, table));
    let mut second = base.to_vec();
    second.push(node(Kind::Table, other_table));
    let paths: [&[Node]; 2] = [&first, &second];

    let read = read(&w.db.store, w.org, w.ws, w.me, &paths).await?;
    assert_eq!(read.subject.state, State::Active);
    assert_eq!(read.subject.teams, vec![w.team]);
    assert_eq!(read.subject.roles, vec![(Role::Viewer, w.team)]);
    assert!(!read.subject.member);
    assert!(!read.subject.own_member);
    assert!(!read.subject.org_admin);
    assert!(read.live);
    assert_eq!(read.rows.len(), 2, "{:?}", read.rows);

    let decisions = decide_many(&w.db.store, w.org, w.ws, w.me, Verb::Read, &paths).await?;
    assert_eq!(decisions[0].outcome, Outcome::Allowed);
    let last = decisions[0].chain.last().ok_or("empty chain")?;
    assert_eq!((last.on, last.at, last.how), (3, 3, How::Team(w.team)));
    assert_eq!(
        decisions[0].chain[0].how,
        How::Role(Role::Viewer, Some(w.team))
    );
    // No verb on the other table (its row is another principal's): not visible.
    assert_eq!(decisions[1].outcome, Outcome::Hidden);
    let writes = decide_many(&w.db.store, w.org, w.ws, w.me, Verb::Write, &paths).await?;
    assert_eq!(writes[0].outcome, Outcome::Denied);
    assert_eq!(writes[1].outcome, Outcome::Hidden);
    Ok(())
}

/// A team's membership is its people's, apart from their own, and a deactivated team gives nothing: no membership, no
/// role and no grant row.
#[tokio::test]
async fn a_member_team_makes_its_people_members_while_it_is_active() -> TestResult {
    let w = world().await?;
    let table = Uuid::new_v4();
    grant(&w, w.ws, READ_TABLE, table, w.team).await?;
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        &[w.org, w.ws, w.team],
    )
    .await?;
    let read = read_workspace(&w.db.store, w.org, w.ws, w.me).await?;
    assert!(read.subject.member);
    assert!(!read.subject.own_member);
    assert_eq!(read.rows.len(), 1, "{:?}", read.rows);

    exec(
        &w.db,
        w.org,
        None,
        "UPDATE principals SET state = 'deactivated', version = version + 1 WHERE id = $1",
        &[w.team],
    )
    .await?;
    let read = read_workspace(&w.db.store, w.org, w.ws, w.me).await?;
    assert!(!read.subject.member);
    assert!(read.subject.teams.is_empty());
    assert!(read.subject.roles.is_empty());
    assert!(read.rows.is_empty(), "{:?}", read.rows);
    Ok(())
}

#[tokio::test]
async fn a_workspace_read_takes_every_row_of_the_holders_there_and_no_one_elses() -> TestResult {
    let w = world().await?;
    let (catalog, schema, table, other_table) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    grant(&w, w.ws, USE_SCHEMA, schema, w.me).await?;
    grant(&w, w.ws, READ_TABLE, table, w.team).await?;
    // Not read: another principal's row here, and my row in another workspace.
    grant(&w, w.ws, READ_TABLE, other_table, w.other).await?;
    grant(&w, w.other_ws, READ_TABLE, other_table, w.me).await?;

    let read = read_workspace(&w.db.store, w.org, w.ws, w.me).await?;
    let mut rows: Vec<_> = read
        .rows
        .iter()
        .map(|row| (row.kind, row.id.clone(), row.verb, row.grantee))
        .collect();
    rows.sort_by_key(|row| row.0.word());
    assert_eq!(read.holds_for, None);
    assert_eq!(
        rows,
        vec![
            (Kind::Schema, schema.to_string(), Verb::Use, w.me),
            (Kind::Table, table.to_string(), Verb::Read, w.team),
        ]
    );
    // Any path in the workspace decides over it, though no path was named before the read.
    let path = [
        node(Kind::Workspace, w.ws),
        node(Kind::Catalog, catalog),
        node(Kind::Schema, schema),
        node(Kind::Table, table),
    ];
    assert_eq!(
        read.decide(w.ws, &path, Verb::Read).outcome,
        Outcome::Allowed
    );
    let mut other = path.to_vec();
    other[3] = node(Kind::Table, other_table);
    assert_eq!(
        read.decide(w.ws, &other, Verb::Read).outcome,
        Outcome::Hidden
    );
    let stamp = read.stamp;

    // A right given in the workspace raises the permission version the read carries.
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version + 1",
        &[w.org, w.ws],
    )
    .await?;
    let again = read_workspace(&w.db.store, w.org, w.ws, w.me).await?;
    assert!(again.stamp.permissions > stamp.permissions);
    Ok(())
}

#[tokio::test]
async fn a_deleted_workspace_or_a_foreign_root_hides_and_an_absent_principal_is_removed()
-> TestResult {
    let w = world().await?;
    let path = [node(Kind::Workspace, w.ws)];
    let foreign = [node(Kind::Workspace, w.other_ws)];
    let paths: [&[Node]; 2] = [&path, &foreign];
    let decisions = decide_many(&w.db.store, w.org, w.ws, w.me, Verb::Use, &paths).await?;
    assert_eq!(decisions[0].outcome, Outcome::Allowed);
    assert_eq!(decisions[1].outcome, Outcome::Hidden);

    let absent = decide_many(&w.db.store, w.org, w.ws, Uuid::new_v4(), Verb::Use, &paths).await?;
    assert_eq!(absent[0].outcome, Outcome::Inactive(State::Absent));

    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "UPDATE workspaces SET deleted_at = now() WHERE org_id = $1 AND id = $2",
        &[w.org, w.ws],
    )
    .await?;
    let decisions = decide_many(&w.db.store, w.org, w.ws, w.me, Verb::Use, &paths).await?;
    assert_eq!(decisions[0].outcome, Outcome::Hidden);
    assert!(decisions[0].chain.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_row_of_an_unknown_verb_fails_the_read() -> TestResult {
    let w = world().await?;
    let table = Uuid::new_v4();
    grant(&w, w.ws, DROP_TABLE, table, w.me).await?;
    let path = [node(Kind::Workspace, w.ws), node(Kind::Table, table)];
    let paths: [&[Node]; 1] = [&path];
    match read(&w.db.store, w.org, w.ws, w.me, &paths).await {
        Err(StoreError::Schema(text)) => assert!(text.contains("DROP"), "{text}"),
        other => return Err(format!("expected a schema error, got {other:?}").into()),
    }
    Ok(())
}

fn event(w: &World, kind: &str, workspace: Option<Uuid>, subject: Uuid) -> Event {
    Event {
        position: 1,
        id: Uuid::new_v4(),
        kind: kind.to_owned(),
        time: jiff::Timestamp::UNIX_EPOCH,
        org_id: w.org,
        workspace_id: workspace,
        subject_type: "grant".to_owned(),
        subject_id: subject,
        seq: 1,
        actor: String::new(),
        data: String::new(),
        schema: 1,
    }
}

#[tokio::test]
async fn the_cache_serves_its_answer_until_the_grant_event_and_never_for_manage() -> TestResult {
    let w = world().await?;
    let (catalog, schema, table) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let path = [
        node(Kind::Workspace, w.ws),
        node(Kind::Catalog, catalog),
        node(Kind::Schema, schema),
        node(Kind::Table, table),
    ];
    let paths: [&[Node]; 1] = [&path];
    let cache = Cache::default();
    let ask = |verb| cache.decide_many(&w.db.store, w.org, w.ws, w.me, verb, &paths);

    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    assert_eq!(cache.len(), 1);
    grant(&w, w.ws, USE_SCHEMA, schema, w.me).await?;
    grant(&w, w.ws, READ_TABLE, table, w.me).await?;
    // Within the time to live and before the event: the kept answer.
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    // Another workspace's event leaves it; this workspace's drops it.
    cache.on_event(&event(&w, "grant.changed", Some(w.other_ws), table));
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    cache.on_event(&event(&w, "grant.changed", Some(w.ws), table));
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Allowed);

    // MANAGE is read every time: nothing kept for it.
    let before = cache.len();
    assert_eq!(ask(Verb::Manage).await?[0].outcome, Outcome::Denied);
    assert_eq!(cache.len(), before);

    // The principal's state change drops its entries.
    cache.on_event(&event(&w, "principal.state_changed", None, w.me));
    assert!(cache.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_cache_that_missed_the_event_does_not_serve_past_a_raised_version() -> TestResult {
    let w = world().await?;
    let (catalog, schema, table) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let path = [
        node(Kind::Workspace, w.ws),
        node(Kind::Catalog, catalog),
        node(Kind::Schema, schema),
        node(Kind::Table, table),
    ];
    let paths: [&[Node]; 1] = [&path];
    // This replica gets no event at all (`on_event` is never called).
    let cache = Cache::default();
    let ask = |verb| cache.decide_many(&w.db.store, w.org, w.ws, w.me, verb, &paths);

    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    grant(&w, w.ws, USE_SCHEMA, schema, w.me).await?;
    grant(&w, w.ws, READ_TABLE, table, w.me).await?;
    assert_eq!(
        ask(Verb::Read).await?[0].outcome,
        Outcome::Hidden,
        "no version raised: the kept answer"
    );
    // A change of a right in the workspace raises its permission version (as `grant_write` does).
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) VALUES ($1, $2, 1) \
         ON CONFLICT (org_id, workspace_id) DO UPDATE SET version = workspace_permission_versions.version + 1",
        &[w.org, w.ws],
    )
    .await?;
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Allowed);
    assert_eq!(cache.len(), 1, "the stale entry was replaced, not added to");

    // An organization-scope change of the principal raises its event sequence (as the org role routes do).
    exec(
        &w.db,
        w.org,
        Some(w.ws),
        "DELETE FROM grants WHERE grantee_id = $1",
        &[w.me],
    )
    .await?;
    assert_eq!(
        ask(Verb::Read).await?[0].outcome,
        Outcome::Allowed,
        "no version raised: the kept answer"
    );
    exec(
        &w.db,
        w.org,
        None,
        "UPDATE principals SET event_seq = event_seq + 1 WHERE id = $1",
        &[w.me],
    )
    .await?;
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    Ok(())
}

/// A state change that raises only the row's `version` (as `provider_sign_in`'s activation does), not `event_seq`,
/// still changes the stamp.
#[tokio::test]
async fn a_state_change_that_raises_only_the_row_version_is_not_served_from_the_cache() -> TestResult
{
    let w = world().await?;
    let path = [node(Kind::Workspace, w.ws)];
    let paths: [&[Node]; 1] = [&path];
    let cache = Cache::default();
    let ask = |verb| cache.decide_many(&w.db.store, w.org, w.ws, w.me, verb, &paths);

    assert_eq!(ask(Verb::Use).await?[0].outcome, Outcome::Allowed);
    exec(
        &w.db,
        w.org,
        None,
        "UPDATE principals SET state = 'deactivated', version = version + 1 WHERE id = $1",
        &[w.me],
    )
    .await?;
    assert_eq!(
        ask(Verb::Use).await?[0].outcome,
        Outcome::Inactive(State::Deactivated),
        "the kept allowed answer is not served past the row's new version"
    );
    Ok(())
}

/// A writer of what a decision reads about the caller outside the workspace row waits for a transaction that
/// holds [`lock_principal`]: the organization role routes' `event_seq` raise, a state change, its own or a team's of
/// it, and a team member's removal.
#[tokio::test]
async fn the_callers_principal_and_team_rows_are_held_until_the_deciding_transaction_ends()
-> TestResult {
    let w = world().await?;
    for sql in [
        "UPDATE principals SET event_seq = event_seq + 1 WHERE id = $1",
        "UPDATE principals SET state = 'deactivated', version = version + 1 WHERE id = $1",
        "UPDATE principals SET state = 'deactivated', version = version + 1 \
         WHERE id IN (SELECT team_id FROM team_members WHERE principal_id = $1)",
        "DELETE FROM team_members WHERE principal_id = $1",
    ] {
        let mut deciding = w.db.store.workspace(w.org, w.ws).await?;
        lock_principal(&mut deciding, w.me).await?;
        let store = w.db.store.clone();
        let (org, me) = (w.org, w.me);
        let writer = tokio::spawn(async move {
            let mut tx = store.organization(org).await?;
            sqlx::query(sql).bind(me).execute(&mut *tx).await?;
            tx.rollback().await?;
            Ok::<_, Box<dyn Error + Send + Sync>>(())
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !writer.is_finished(),
            "{sql}: did not wait on the deciding transaction"
        );
        deciding.commit().await?;
        writer.await?.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Gives every row on `object` an end `seconds` from now; a past end gets an earlier `granted_at`, as the constraint
/// wants. Runs as a superuser: the application's role cannot see a row it has made lapse.
async fn ends_in(w: &World, object: Uuid, seconds: f64) -> TestResult {
    let mut admin = w.db.connect_admin().await?;
    let done = sqlx::query(
        "UPDATE grants SET granted_at = now() - interval '2 hours', \
         expires_at = clock_timestamp() + make_interval(secs => $2) WHERE object_id = $1::text",
    )
    .bind(object)
    .bind(seconds)
    .execute(&mut admin)
    .await?;
    assert!(done.rows_affected() > 0, "no row on {object}");
    Ok(())
}

/// A table's path in `w.ws`, with `USE` on its schema for `me`, without an end.
async fn table_path(w: &World) -> Result<([Node; 4], Uuid), Box<dyn Error>> {
    let (catalog, schema, table) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    grant(w, w.ws, USE_SCHEMA, schema, w.me).await?;
    let path = [
        node(Kind::Workspace, w.ws),
        node(Kind::Catalog, catalog),
        node(Kind::Schema, schema),
        node(Kind::Table, table),
    ];
    Ok((path, table))
}

/// No sweep runs here: the end alone takes the right away, for the read of some paths and of the whole workspace
/// (the Iceberg gate's and the statement check's).
#[tokio::test]
async fn a_row_gives_nothing_from_its_end_on_while_the_table_still_holds_it() -> TestResult {
    let w = world().await?;
    let (path, table) = table_path(&w).await?;
    let paths: [&[Node]; 1] = [&path];
    grant(&w, w.ws, READ_TABLE, table, w.me).await?;

    ends_in(&w, table, 3600.0).await?;
    for got in [
        read(&w.db.store, w.org, w.ws, w.me, &paths).await?,
        read_workspace(&w.db.store, w.org, w.ws, w.me).await?,
    ] {
        assert_eq!(got.rows.len(), 2, "{:?}", got.rows);
        assert_eq!(
            got.rows.iter().filter(|r| r.expires_at.is_some()).count(),
            1,
            "{:?}",
            got.rows
        );
        let holds = got.holds_for.ok_or("no bound on how long it holds")?;
        assert!(
            holds > Duration::from_secs(3000) && holds <= Duration::from_secs(3600),
            "{holds:?}"
        );
        let decision = got.decide(w.ws, &path, Verb::Read);
        assert_eq!(decision.outcome, Outcome::Allowed);
        assert!(decision.chain[3].expires_at.is_some());
        assert!(decision.chain[2].expires_at.is_none());
    }

    ends_in(&w, table, -1.0).await?;
    for got in [
        read(&w.db.store, w.org, w.ws, w.me, &paths).await?,
        read_workspace(&w.db.store, w.org, w.ws, w.me).await?,
    ] {
        assert_eq!(got.rows.len(), 1, "{:?}", got.rows);
        assert_eq!(got.holds_for, None);
        assert_eq!(got.decide(w.ws, &path, Verb::Read).outcome, Outcome::Hidden);
    }
    let batch = decide_many(&w.db.store, w.org, w.ws, w.me, Verb::Read, &paths).await?;
    assert_eq!(batch[0].outcome, Outcome::Hidden);
    Ok(())
}

#[tokio::test]
async fn the_chain_names_a_grant_with_an_end_only_when_no_other_gives_the_right() -> TestResult {
    let w = world().await?;
    let (path, table) = table_path(&w).await?;
    let paths: [&[Node]; 1] = [&path];
    grant(&w, w.ws, READ_TABLE, table, w.me).await?;
    ends_in(&w, table, 3600.0).await?;
    let link = |got: &krishiv_platform_access::read::Read| {
        got.decide(w.ws, &path, Verb::Read)
            .chain
            .last()
            .map(|l| (l.how, l.expires_at.is_some()))
    };
    let alone = read(&w.db.store, w.org, w.ws, w.me, &paths).await?;
    assert_eq!(link(&alone), Some((How::Direct, true)));

    // The team's grant has no end: it is the one that still holds tomorrow.
    grant(&w, w.ws, READ_TABLE, table, w.team).await?;
    let both = read(&w.db.store, w.org, w.ws, w.me, &paths).await?;
    assert_eq!(link(&both), Some((How::Team(w.team), false)));
    Ok(())
}

/// The time to live is an hour here, so only the row's own end can drop the entry.
#[tokio::test]
async fn the_cache_does_not_serve_a_decision_past_the_end_of_a_row_it_was_read_from() -> TestResult
{
    let w = world().await?;
    let (path, table) = table_path(&w).await?;
    let paths: [&[Node]; 1] = [&path];
    grant(&w, w.ws, READ_TABLE, table, w.me).await?;
    let cache = Cache::new(Duration::from_secs(3600));
    let ask = |verb| cache.decide_many(&w.db.store, w.org, w.ws, w.me, verb, &paths);
    ends_in(&w, table, 8.0).await?;
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Allowed);
    assert_eq!(cache.len(), 1);
    tokio::time::sleep(Duration::from_millis(8100)).await;
    assert_eq!(ask(Verb::Read).await?[0].outcome, Outcome::Hidden);
    Ok(())
}
