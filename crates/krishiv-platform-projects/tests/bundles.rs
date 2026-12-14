// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Storing bundles against a test database: who holds what, what goes at each limit, and the workspace's lock.

use std::error::Error;

use krishiv_platform_projects::bundles::{Bundle, NotStored, UPLOADS, UPLOADS_IN_ALL, hash, store};
use krishiv_platform_projects::room::{Full, Limits, Removed};
use krishiv_platform_projects::stored;
use krishiv_platform_testkit::TestDb;
use uuid::Uuid;

mod route;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const ROOMY: Limits = Limits {
    principal: 1_000_000,
    workspace: 1_000_000,
};

struct World {
    db: TestDb,
    org: Uuid,
    ws: Uuid,
    ann: Uuid,
    bob: Uuid,
}

async fn world() -> TestResult<World> {
    let db = TestDb::new().await?;
    let [org, ws, ann, bob] = [(); 4].map(|()| Uuid::new_v4());
    let label = format!("l{}", org.simple());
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
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'Ann', 'ann', 'ann@example.com', 'ann@example.com'), \
         ($1, $3, 'person', 'Bob', 'bob', 'bob@example.com', 'bob@example.com')",
    )
    .bind(org)
    .bind(ann)
    .bind(bob)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(World {
        db,
        org,
        ws,
        ann,
        bob,
    })
}

impl World {
    fn bundle<'a>(&self, uploader: Uuid, tar: &'a [u8]) -> Bundle<'a> {
        Bundle {
            org: self.org,
            workspace: self.ws,
            project: "sales",
            uploader,
            tar,
            hash: hash(tar),
        }
    }

    async fn upload(&self, who: Uuid, tar: &[u8], limits: Limits) -> TestResult<Removed> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let removed = store(&mut tx, self.bundle(who, tar), limits).await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Runs `sql` with the organization, the workspace and `ids` as its first parameters, then `hashes`.
    async fn exec(&self, sql: &'static str, ids: &[Uuid], hashes: &[&[u8]]) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let mut query = sqlx::query(sql).bind(self.org).bind(self.ws);
        for id in ids {
            query = query.bind(*id);
        }
        for tar in hashes {
            query = query.bind(hash(tar).to_vec());
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The stored tars and how many upload rows there are.
    async fn stored(&self) -> TestResult<(Vec<Vec<u8>>, i64)> {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        let tars = sqlx::query_scalar("SELECT bytes FROM project_blobs ORDER BY bytes")
            .fetch_all(&mut *tx)
            .await?;
        let uploads = sqlx::query_scalar("SELECT count(*) FROM project_bundles")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok((tars, uploads))
    }

    /// A shared target of Ann's in the project `sales`.
    async fn target(&self) -> TestResult<Uuid> {
        let [project, name, target] = [(); 3].map(|()| Uuid::new_v4());
        self.exec(
            "INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ($1, $2, $3, 'sales', $4)",
            &[project, self.ann],
            &[],
        )
        .await?;
        self.exec(
            "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
             VALUES ($1, $2, $3, $4, 'prod', false, $5)",
            &[name, project, self.ann],
            &[],
        )
        .await?;
        self.exec(
            "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
             VALUES ($1, $2, $3, $4, false, $5)",
            &[target, name, self.ann],
            &[],
        )
        .await?;
        Ok(target)
    }
}

/// The limit that refused an upload, if one did.
fn refusal(answer: TestResult<Removed>) -> Option<Full> {
    match answer.err()?.downcast_ref::<NotStored>() {
        Some(NotStored::Full(full)) => Some(*full),
        _ => None,
    }
}

#[tokio::test]
async fn two_people_upload_the_same_files_and_each_has_a_row() -> TestResult {
    let w = world().await?;
    drop(w.upload(w.ann, b"same", ROOMY).await?);
    drop(w.upload(w.bob, b"same", ROOMY).await?);
    drop(w.upload(w.ann, b"same", ROOMY).await?);
    assert_eq!(w.stored().await?, (vec![b"same".to_vec()], 2));
    // Each is charged for all of it, so Bob's limit does not show that the bytes were there.
    let small = Limits {
        principal: 3,
        ..ROOMY
    };
    let refused = refusal(w.upload(w.bob, b"four", small).await);
    assert_eq!(refused, Some(Full::Principal));
    Ok(())
}

#[tokio::test]
async fn the_next_upload_at_the_limit_takes_the_place_of_the_oldest() -> TestResult {
    let w = world().await?;
    let limit = usize::try_from(UPLOADS)?;
    drop(w.upload(w.bob, b"of bob", ROOMY).await?);
    for n in 0..limit {
        drop(w.upload(w.ann, format!("{n:03}").as_bytes(), ROOMY).await?);
    }
    // Uploading the oldest again makes it the newest.
    drop(w.upload(w.ann, b"000", ROOMY).await?);
    let removed = w.upload(w.ann, b"new", ROOMY).await?;
    assert_eq!(
        removed.blobs.into_iter().collect::<Vec<_>>(),
        [hash(b"001")]
    );
    let (tars, uploads) = w.stored().await?;
    assert_eq!(uploads, UPLOADS + 1);
    for kept in ["000", "new", "of bob"] {
        assert!(tars.contains(&kept.as_bytes().to_vec()), "{kept} is there");
    }
    Ok(())
}

#[tokio::test]
async fn uploads_to_many_names_stop_growing() -> TestResult {
    let w = world().await?;
    // Each name is of a project that does not exist, and one byte is all it costs.
    w.exec(
        "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) VALUES ($1, $2, $3, 'x', 1)",
        &[],
        &[b"x"],
    )
    .await?;
    w.exec(
        "INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash, uploaded_at) \
         SELECT $1, $2, gen_random_uuid(), 'p' || n, $3, $4, now() - interval '1 hour' + n * interval '1 second' \
         FROM generate_series(1, 500) n",
        &[w.ann],
        &[b"x"],
    )
    .await?;
    assert_eq!(w.stored().await?.1, UPLOADS_IN_ALL);
    for name in ["q1", "q2"] {
        let mut tx = w.db.store.workspace(w.org, w.ws).await?;
        let bundle = Bundle {
            project: name,
            ..w.bundle(w.ann, b"x")
        };
        let removed = store(&mut tx, bundle, ROOMY).await?;
        tx.commit().await?;
        assert_eq!(removed.uploads.len(), 1, "{name}");
    }
    // Bob's count is his own.
    drop(w.upload(w.bob, b"x", ROOMY).await?);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT project_name FROM project_bundles WHERE project_name IN ('p1', 'p2', 'p3', 'q1', 'q2') \
         ORDER BY project_name",
    )
    .fetch_all(&mut *tx)
    .await?;
    assert_eq!(names, ["p3", "q1", "q2"]);
    assert_eq!(w.stored().await?.1, UPLOADS_IN_ALL + 1);
    Ok(())
}

#[tokio::test]
async fn the_same_upload_again_removes_what_an_expired_plan_left() -> TestResult {
    let w = world().await?;
    for tar in [&b"tar"[..], b"set"] {
        drop(w.upload(w.ann, tar, ROOMY).await?);
    }
    let target = w.target().await?;
    w.exec(
        "INSERT INTO project_plans (org_id, workspace_id, id, target_id, made_by, bundle_hash, resolved_hash, \
                                    changes, drift, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, '[]', '[]', now() - interval '1 minute')",
        &[Uuid::new_v4(), target, w.ann],
        &[b"tar", b"set"],
    )
    .await?;
    w.exec(
        "DELETE FROM project_bundles WHERE org_id = $1 AND workspace_id = $2 AND hash = $3",
        &[],
        &[b"set"],
    )
    .await?;
    let removed = w.upload(w.ann, b"tar", ROOMY).await?;
    assert_eq!(
        removed.blobs.into_iter().collect::<Vec<_>>(),
        [hash(b"set")]
    );
    assert_eq!(w.stored().await?, (vec![b"tar".to_vec()], 1));
    Ok(())
}

#[tokio::test]
async fn a_refused_upload_changes_nothing() -> TestResult {
    let w = world().await?;
    drop(w.upload(w.ann, b"0123456789", ROOMY).await?);
    let before = w.stored().await?;
    let limits = Limits {
        workspace: 12,
        ..ROOMY
    };
    let refused = refusal(w.upload(w.bob, b"0123456789abc", limits).await);
    assert_eq!(refused, Some(Full::Workspace));
    assert_eq!(w.stored().await?, before);
    Ok(())
}

#[tokio::test]
async fn two_uploads_at_once_do_not_both_take_the_last_room() -> TestResult {
    let w = world().await?;
    let limits = Limits {
        workspace: 10,
        ..ROOMY
    };
    let (a, b) = tokio::join!(
        w.upload(w.ann, b"aaaaaaaa", limits),
        w.upload(w.bob, b"bbbbbbbb", limits)
    );
    // The second waits for the first, sees its bytes and takes them: nothing else is left to take.
    drop(a?);
    drop(b?);
    let (tars, uploads) = w.stored().await?;
    assert_eq!((tars.len(), uploads), (1, 1));
    Ok(())
}

#[tokio::test]
async fn expired_plans_go_and_what_a_target_needs_stays() -> TestResult {
    let w = world().await?;
    for tar in [
        &b"old tar"[..],
        b"old set",
        b"now tar",
        b"now set",
        b"plan set",
    ] {
        drop(w.upload(w.ann, tar, ROOMY).await?);
    }
    let target = w.target().await?;
    let [old, now, plan] = [(); 3].map(|()| Uuid::new_v4());
    // Two deployments of Bob's: `old` is the default rollback of `now`.
    w.exec(
        "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                          resolved_hash, outcome, ended_at, created_at) \
         VALUES ($1, $2, $3, $5, $6, $7, $8, 'done', now(), now() - interval '1 hour'), \
                ($1, $2, $4, $5, $6, $9, $10, 'done', now(), now())",
        &[old, now, target, w.bob],
        &[b"old tar", b"old set", b"now tar", b"now set"],
    )
    .await?;
    w.exec(
        "UPDATE project_targets SET current_deployment_id = $3 \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $4",
        &[now, target],
        &[],
    )
    .await?;
    w.exec(
        "INSERT INTO project_plans (org_id, workspace_id, id, target_id, made_by, bundle_hash, resolved_hash, \
                                    changes, drift, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, '[]', '[]', now() - interval '1 minute')",
        &[plan, target, w.ann],
        &[b"now tar", b"plan set"],
    )
    .await?;

    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    stored::lock(&mut tx, w.org, w.ws).await?;
    let storage = stored::read(&mut tx).await?;
    tx.commit().await?;
    assert!(storage.plans.is_empty());
    assert!(storage.deployments.values().all(|d| d.protected));
    assert_eq!(storage.deployments.len(), 2);

    // Only `plan set` (8 bytes) may go: the other four are what the target needs.
    let limits = Limits {
        workspace: 4 * 7 + 8,
        ..ROOMY
    };
    let removed = w.upload(w.bob, b"eight by", limits).await?;
    assert_eq!(
        removed.blobs.into_iter().collect::<Vec<_>>(),
        [hash(b"plan set")]
    );
    let refused = refusal(w.upload(w.bob, b"nine byte", limits).await);
    assert_eq!(refused, Some(Full::Workspace));

    // With a newer current deployment `old` is protected no more, and loses its resources for good.
    w.exec(
        "UPDATE project_deployments SET outcome = 'cancelled' \
         WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        &[old],
        &[],
    )
    .await?;
    let removed = w.upload(w.bob, b"fifteen bytes !", limits).await?;
    assert_eq!(removed.lost.into_iter().collect::<Vec<_>>(), [old]);
    let mut tx = w.db.store.workspace(w.org, w.ws).await?;
    let storage: Vec<String> =
        sqlx::query_scalar("SELECT storage FROM project_deployments ORDER BY created_at")
            .fetch_all(&mut *tx)
            .await?;
    assert_eq!(storage, ["lost", "held"]);
    Ok(())
}
