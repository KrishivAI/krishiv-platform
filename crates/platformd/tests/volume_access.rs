// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who reaches a volume's files through `serve`'s access check: a grant on the volume or on anything above it, the
//! owner of any of them, directly or through a team, with `USE` on everything above the volume; nobody else, and
//! nobody once the right or the volume is gone.

use std::error::Error;

use krishiv_platform_api::access::{AccessCheck as _, HoldsCheck as _};
use krishiv_platform_api::{Caller, Credential, RouteEntry};
use krishiv_platform_catalog::volumes::move_route::MOVE_FILE;
use krishiv_platform_catalog::volumes::restore_route::RESTORE_FILE;
use krishiv_platform_catalog::volumes::route::{DELETE_FILE, LIST_FILES, READ_FILE};
use krishiv_platform_catalog::volumes::upload_route::{
    ABORT_UPLOAD, COMPLETE_UPLOAD, GET_UPLOAD, START_UPLOAD,
};
use krishiv_platform_catalog::volumes::versions_route::LIST_FILE_VERSIONS;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ErrorCode, PlatformId as _, VolumeId, WorkspaceId};
use platformd::volume_access::PublicCheck;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

struct World {
    db: TestDb,
    check: PublicCheck,
    org: Uuid,
    ws: Uuid,
    /// Owns the catalog, the schema and the volume.
    owner: Uuid,
    catalog: Uuid,
    schema: Uuid,
    volume: Uuid,
}

impl World {
    /// One statement in the workspace's transaction, or in the organization's when `ws` is `None`.
    async fn exec(&self, ws: Option<Uuid>, sql: &'static str, binds: &[Uuid]) -> TestResult {
        exec(&self.db, self.org, ws, sql, binds).await
    }

    async fn principal(&self, kind: &'static str) -> Result<Uuid, Box<dyn Error>> {
        principal(&self.db, self.org, kind).await
    }

    /// A service principal with `USE` on the workspace and its catalogs (the role `viewer`) and on the schema.
    async fn entrant(&self) -> Result<Uuid, Box<dyn Error>> {
        let id = self.principal("service").await?;
        self.role(self.ws, id, "viewer").await?;
        self.grant("schema", self.schema, "USE", id).await?;
        Ok(id)
    }

    async fn role(&self, ws: Uuid, who: Uuid, role: &str) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, ws).await?;
        sqlx::query(
            "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES ($1, $2, $3, $4, $3)",
        )
        .bind(self.org)
        .bind(ws)
        .bind(who)
        .bind(role)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn grant(&self, object: &str, id: Uuid, verb: &str, to: Uuid) -> TestResult {
        self.grant_on(object, &id.to_string(), verb, to).await
    }

    async fn grant_on(&self, object: &str, id: &str, verb: &str, to: Uuid) -> TestResult {
        let mut tx = self.db.store.workspace(self.org, self.ws).await?;
        sqlx::query(
            "INSERT INTO grants (org_id, workspace_id, id, object_type, object_id, verb, kind, grantee_id, granted_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, $4, $5, '', $6, $6)",
        )
        .bind(self.org)
        .bind(self.ws)
        .bind(object)
        .bind(id)
        .bind(verb)
        .bind(to)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A grant of `verb` to `to` on the folder `prefix` of the volume.
    async fn folder_grant(&self, prefix: &str, verb: &str, to: Uuid) -> TestResult {
        let object = format!("{}/{prefix}", self.volume);
        self.grant_on("volume_path", &object, verb, to).await
    }

    /// Whether `who` may list the volume's files under `prefix`, as the listing's handler asks.
    async fn holds_at(&self, who: Uuid, prefix: &str) -> Result<bool, Box<dyn Error>> {
        let caller = Caller {
            org_id: self.org,
            principal_id: who,
        };
        let params = [
            ("ws", WorkspaceId::from_uuid(self.ws).to_string()),
            ("vol", VolumeId::from_uuid(self.volume).to_string()),
            ("path", prefix.to_owned()),
        ]
        .map(|(name, value)| (name.to_owned(), value));
        Ok(self.check.holds(&caller, "read", "volume", &params).await?)
    }

    /// The answers of read and delete on the file `file` of the volume.
    async fn ask_file(&self, who: Uuid, file: &str) -> Result<[u16; 2], Box<dyn Error>> {
        let params = [
            ("ws", WorkspaceId::from_uuid(self.ws).to_string()),
            ("vol", VolumeId::from_uuid(self.volume).to_string()),
            ("path", file.to_owned()),
        ];
        Ok([
            self.ask_with(who, &READ_FILE, &params).await?,
            self.ask_with(who, &DELETE_FILE, &params).await?,
        ])
    }

    /// `200`, `403` or `404` for `who` on `entry` of the volume `{vol}` in the workspace `ws`.
    async fn ask_at(
        &self,
        who: Uuid,
        entry: &'static RouteEntry,
        ws: Uuid,
        vol: String,
    ) -> Result<u16, Box<dyn Error>> {
        let params = [("ws", WorkspaceId::from_uuid(ws).to_string()), ("vol", vol)];
        self.ask_with(who, entry, &params).await
    }

    async fn ask_with(
        &self,
        who: Uuid,
        entry: &'static RouteEntry,
        params: &[(&str, String)],
    ) -> Result<u16, Box<dyn Error>> {
        let caller = Caller {
            org_id: self.org,
            principal_id: who,
        };
        let Credential::Needs {
            verb,
            resource_kind,
        } = entry.credential
        else {
            return Err("the route needs no right".into());
        };
        let params: Vec<(String, String)> = params
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        match self
            .check
            .check(&caller, verb, resource_kind, entry, &params)
            .await
        {
            Ok(()) => Ok(200),
            Err(e) if e.code() == ErrorCode::PermissionDenied => Ok(403),
            Err(e) if e.code() == ErrorCode::NotFound => Ok(404),
            Err(e) => Err(format!("unexpected answer {e:?}").into()),
        }
    }

    /// The answers of list, read and delete.
    async fn ask(&self, who: Uuid) -> Result<[u16; 3], Box<dyn Error>> {
        let vol = VolumeId::from_uuid(self.volume).to_string();
        Ok([
            self.ask_at(who, &LIST_FILES, self.ws, vol.clone()).await?,
            self.ask_at(who, &READ_FILE, self.ws, vol.clone()).await?,
            self.ask_at(who, &DELETE_FILE, self.ws, vol).await?,
        ])
    }
}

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
    for bind in binds {
        query = query.bind(*bind);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn principal(db: &TestDb, org: Uuid, kind: &'static str) -> Result<Uuid, Box<dyn Error>> {
    let id = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key) VALUES ($1, $2, $3, $4, $4)",
    )
    .bind(org)
    .bind(id)
    .bind(kind)
    .bind(id.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn workspace(db: &TestDb, org: Uuid) -> Result<Uuid, Box<dyn Error>> {
    let ws = Uuid::new_v4();
    exec(
        db,
        org,
        None,
        "INSERT INTO endpoint_labels (region, label) VALUES ('local', $1::text)",
        &[ws],
    )
    .await?;
    exec(
        db,
        org,
        None,
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, $2::text, $2::text, $2::text, 'local', 'active')",
        &[org, ws],
    )
    .await?;
    Ok(ws)
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    exec(
        &db,
        org,
        None,
        "INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')",
        &[org],
    )
    .await?;
    let ws = workspace(&db, org).await?;
    let owner = principal(&db, org, "service").await?;
    let (catalog, schema, volume) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (sql, binds) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
            vec![org, ws, catalog, owner],
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
            vec![org, ws, schema, catalog, owner],
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
            vec![org, ws, volume, schema, owner],
        ),
        (
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
            vec![org, ws, volume, owner],
        ),
    ] {
        exec(&db, org, Some(ws), sql, &binds).await?;
    }
    let w = World {
        check: PublicCheck::new(&db.store),
        db,
        org,
        ws,
        owner,
        catalog,
        schema,
        volume,
    };
    w.role(ws, owner, "viewer").await?;
    Ok(w)
}

#[tokio::test]
async fn a_grant_on_the_volume_or_above_it_reaches_its_files() -> TestResult {
    let w = world().await?;
    assert_eq!(w.ask(w.owner).await?, [200, 200, 200], "the owner");
    let stranger = w.principal("service").await?;
    assert_eq!(w.ask(stranger).await?, [404, 404, 404], "no right at all");
    assert_eq!(
        w.ask(w.entrant().await?).await?,
        [404, 404, 404],
        "`USE` above the volume and nothing on it"
    );
    w.grant("volume", w.volume, "READ", stranger).await?;
    assert_eq!(
        w.ask(stranger).await?,
        [404, 404, 404],
        "a grant without `USE` above the volume"
    );
    for (object, id) in [
        ("volume", w.volume),
        ("schema", w.schema),
        ("catalog", w.catalog),
        ("workspace", w.ws),
    ] {
        let reader = w.entrant().await?;
        w.grant(object, id, "READ", reader).await?;
        assert_eq!(
            w.ask(reader).await?,
            [200, 200, 403],
            "READ on the {object}"
        );
        let writer = w.entrant().await?;
        w.grant(object, id, "WRITE", writer).await?;
        assert_eq!(w.ask(writer).await?[2], 200, "WRITE on the {object}");
    }
    Ok(())
}

#[tokio::test]
async fn an_organization_admin_gets_no_file_from_the_role() -> TestResult {
    let w = world().await?;
    let admin = w.principal("service").await?;
    w.exec(
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[w.org, admin],
    )
    .await?;
    assert_eq!(w.ask(admin).await?, [403, 403, 403]);
    Ok(())
}

#[tokio::test]
async fn a_team_member_loses_the_files_with_the_membership_and_a_holder_with_the_grant()
-> TestResult {
    let w = world().await?;
    let (team, member) = (w.principal("team").await?, w.entrant().await?);
    w.exec(
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, team, member],
    )
    .await?;
    w.grant("schema", w.schema, "READ", team).await?;
    assert_eq!(w.ask(member).await?, [200, 200, 403]);
    // Asked at once, with no outbox event read in between.
    w.exec(
        None,
        "DELETE FROM team_members WHERE team_id = $1 AND principal_id = $2",
        &[team, member],
    )
    .await?;
    assert_eq!(w.ask(member).await?, [404, 404, 404]);

    let holder = w.entrant().await?;
    w.grant("volume", w.volume, "READ", holder).await?;
    assert_eq!(w.ask(holder).await?, [200, 200, 403]);
    w.exec(
        Some(w.ws),
        "DELETE FROM grants WHERE grantee_id = $1 AND object_type = 'volume'",
        &[holder],
    )
    .await?;
    assert_eq!(w.ask(holder).await?, [404, 404, 404]);
    Ok(())
}

#[tokio::test]
async fn a_volume_that_is_not_there_is_absent_even_to_its_owner() -> TestResult {
    let w = world().await?;
    let vol = VolumeId::from_uuid(w.volume).to_string();
    for wrong in [
        VolumeId::from_uuid(Uuid::new_v4()).to_string(),
        w.volume.to_string(),
        "v".to_owned(),
    ] {
        let got = w.ask_at(w.owner, &LIST_FILES, w.ws, wrong.clone()).await?;
        assert_eq!(got, 404, "{wrong}");
    }
    // Another workspace of the organization does not hold it, even for a caller with every right there.
    let other = workspace(&w.db, w.org).await?;
    w.role(other, w.owner, "admin").await?;
    assert_eq!(w.ask_at(w.owner, &LIST_FILES, other, vol).await?, 404);

    assert_eq!(w.ask(w.owner).await?, [200, 200, 200]);
    w.exec(
        Some(w.ws),
        "UPDATE schemas SET deleted_at = now(), purge_after = now() + interval '7 days' WHERE id = $1",
        &[w.schema],
    )
    .await?;
    assert_eq!(
        w.ask(w.owner).await?,
        [404, 404, 404],
        "under a dropped schema"
    );
    Ok(())
}

#[tokio::test]
async fn a_grant_on_a_folder_reaches_the_files_under_it_and_no_other() -> TestResult {
    let w = world().await?;
    let reader = w.entrant().await?;
    w.folder_grant("in/a/", "READ", reader).await?;
    for under in ["in/a/x.csv", "in/a/b/x.csv"] {
        assert_eq!(w.ask_file(reader, under).await?, [200, 403], "{under}");
    }
    for outside in ["in/a", "in/a.csv", "in/ab/x.csv", "in/x.csv", "IN/a/x.csv"] {
        assert_eq!(w.ask_file(reader, outside).await?, [404, 404], "{outside}");
    }
    let writer = w.entrant().await?;
    w.folder_grant("in/", "WRITE", writer).await?;
    assert_eq!(w.ask_file(writer, "in/a/x.csv").await?[1], 200);
    // A file's versions and its restore name the file too.
    let file = |path: &str| {
        [
            ("ws", WorkspaceId::from_uuid(w.ws).to_string()),
            ("vol", VolumeId::from_uuid(w.volume).to_string()),
            ("path", path.to_owned()),
        ]
    };
    let inside = file("in/a/x.csv");
    assert_eq!(w.ask_with(reader, &LIST_FILE_VERSIONS, &inside).await?, 200);
    assert_eq!(w.ask_with(reader, &RESTORE_FILE, &inside).await?, 403);
    assert_eq!(w.ask_with(writer, &RESTORE_FILE, &inside).await?, 200);
    let outside = file("out/x.csv");
    for entry in [&LIST_FILE_VERSIONS, &RESTORE_FILE] {
        assert_eq!(w.ask_with(writer, entry, &outside).await?, 404);
    }
    // A move's destination is in the body, which no folder decision sees: a move takes the volume's `WRITE`.
    let params = [
        ("ws", WorkspaceId::from_uuid(w.ws).to_string()),
        ("vol", VolumeId::from_uuid(w.volume).to_string()),
        ("path", "in/a/x.csv".to_owned()),
    ];
    assert_eq!(w.ask_with(writer, &MOVE_FILE, &params).await?, 404);

    let stranger = w.principal("service").await?;
    w.folder_grant("in/", "READ", stranger).await?;
    assert_eq!(
        w.ask_file(stranger, "in/x.csv").await?,
        [404, 404],
        "a grant without `USE` above the volume"
    );
    Ok(())
}

#[tokio::test]
async fn a_folder_grantee_reaches_the_listing_and_holds_its_folders_alone() -> TestResult {
    let w = world().await?;
    let reader = w.entrant().await?;
    let params = [
        ("ws", WorkspaceId::from_uuid(w.ws).to_string()),
        ("vol", VolumeId::from_uuid(w.volume).to_string()),
    ];
    assert_eq!(w.ask_with(reader, &LIST_FILES, &params).await?, 404);
    w.folder_grant("in/a/", "READ", reader).await?;
    assert_eq!(w.ask_with(reader, &LIST_FILES, &params).await?, 200);
    for under in ["in/a/", "in/a/b/", "in/a/x"] {
        assert!(w.holds_at(reader, under).await?, "{under}");
    }
    for outside in ["", "in/", "in/a", "in/ab/", "IN/a/"] {
        assert!(!w.holds_at(reader, outside).await?, "{outside}");
    }
    // A grant that does not give `READ` lists nothing.
    let writer = w.entrant().await?;
    w.folder_grant("in/", "WRITE", writer).await?;
    assert_ne!(w.ask_with(writer, &LIST_FILES, &params).await?, 200);
    // A grant without `USE` above the volume.
    let stranger = w.principal("service").await?;
    w.folder_grant("in/", "READ", stranger).await?;
    assert_eq!(w.ask_with(stranger, &LIST_FILES, &params).await?, 404);
    // A team's grant counts for its members.
    let member = w.entrant().await?;
    let team = w.principal("team").await?;
    w.exec(
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[w.org, team, member],
    )
    .await?;
    w.folder_grant("out/", "READ", team).await?;
    assert_eq!(w.ask_with(member, &LIST_FILES, &params).await?, 200);
    Ok(())
}

#[tokio::test]
async fn a_folder_writer_reaches_the_upload_routes_and_a_folder_reader_does_not() -> TestResult {
    let w = world().await?;
    let params = [
        ("ws", WorkspaceId::from_uuid(w.ws).to_string()),
        ("vol", VolumeId::from_uuid(w.volume).to_string()),
    ];
    let writer = w.entrant().await?;
    w.folder_grant("in/", "WRITE", writer).await?;
    let reader = w.entrant().await?;
    w.folder_grant("in/", "READ", reader).await?;
    for entry in [&START_UPLOAD, &COMPLETE_UPLOAD, &ABORT_UPLOAD, &GET_UPLOAD] {
        assert_eq!(w.ask_with(writer, entry, &params).await?, 200);
        assert_ne!(w.ask_with(reader, entry, &params).await?, 200);
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_under_a_foreign_catalog_takes_the_foreign_catalogs_grants() -> TestResult {
    let w = world().await?;
    w.exec(
        Some(w.ws),
        "UPDATE catalogs SET kind = 'foreign', connection_id = gen_random_uuid(), \
         options = '{\"database\": \"db\"}'::jsonb WHERE id = $1",
        &[w.catalog],
    )
    .await?;
    assert_eq!(
        w.ask(w.owner).await?,
        [200, 200, 403],
        "`MANAGE` gives no `WRITE` in a foreign catalog"
    );
    let reader = w.entrant().await?;
    w.grant("foreign_catalog", w.catalog, "USE", reader).await?;
    w.grant("foreign_catalog", w.catalog, "READ", reader)
        .await?;
    assert_eq!(w.ask(reader).await?, [200, 200, 403]);
    w.grant("foreign_catalog", w.catalog, "WRITE", reader)
        .await?;
    assert_eq!(
        w.ask(reader).await?[2],
        403,
        "a `WRITE` row on the foreign catalog itself"
    );
    w.grant("schema", w.schema, "WRITE", reader).await?;
    assert_eq!(w.ask(reader).await?[2], 200, "a `WRITE` row inside it");
    Ok(())
}
