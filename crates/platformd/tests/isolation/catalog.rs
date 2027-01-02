// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Catalogs, schemas, objects, volumes and their files, branches, context items, connections, storage credentials,
//! external locations and the trash.

use std::error::Error;
use std::sync::Arc;

use axum::http::StatusCode;
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{ApiRouter, FrameConfig, Listener, RouteTable};
use krishiv_platform_catalog::volumes::route as volume_routes;
use krishiv_platform_catalog::volumes::route::{Files, mount_files};
use krishiv_platform_ext::storage::checksum;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    BranchId, ConnectionId, ExternalLocationId, FileWriteHandleId, PlatformId, StorageCredentialId,
    VolumeId, WorkspaceId,
};
use platformd::volume_access::PublicCheck;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Class, NAMES_NO_OBJECT, Side, TestResult, assert_own_figures, assert_own_only, classes,
    error_shape, exec, leaks, public_gets, world,
};

/// The public `GET`s of the area, classified.
pub(crate) const CLASSES: &[(&str, Class)] = &[
    (
        "/api/v1/w/{ws}/result-shares",
        Class::NotInSuite(
            "catalog's `a_share_is_absent_from_another_workspace`: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/result-shares/{share}",
        Class::NotInSuite(
            "catalog's `a_share_is_absent_from_another_workspace`: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/result-shares/{share}/rows",
        Class::NotInSuite(
            "catalog's `a_share_is_absent_from_another_workspace`: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/table-loads/{operation}/preview",
        Class::NotInSuite(
            "computes' `a_previews_rows_are_kept_for_its_person_only`: this suite does not mount computes yet",
        ),
    ),
    ("/api/v1/w/{ws}/volumes/{vol}/files", Class::VolumeFiles),
    (
        "/api/v1/w/{ws}/volumes/{vol}/files/{path}",
        Class::VolumeFiles,
    ),
    (
        "/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions",
        Class::VolumeFiles,
    ),
    (
        "/api/v1/w/{ws}/volumes/{vol}/uploads/{handle}",
        Class::VolumeFiles,
    ),
    ("/api/v1/w/{ws}/dropped", Class::Workspace),
    ("/api/v1/w/{ws}/catalogs", Class::Workspace),
    ("/api/v1/w/{ws}/catalogs/{cat}", Class::Securable),
    ("/api/v1/w/{ws}/catalogs/{cat}/schemas", Class::Securable),
    (
        "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables",
        Class::ForeignDatabase,
    ),
    (
        "/api/v1/w/{ws}/catalogs/{cat}/schemas/{sch}/tables/{tbl}",
        Class::ForeignDatabase,
    ),
    ("/api/v1/w/{ws}/schemas/{sch}", Class::Securable),
    ("/api/v1/w/{ws}/schemas/{sch}/objects", Class::Securable),
    ("/api/v1/w/{ws}/objects/{id}", Class::Securable),
    ("/api/v1/w/{ws}/lookup", Class::Securable),
    ("/api/v1/w/{ws}/search", Class::Securable),
    ("/api/v1/w/{ws}/tables/{id}/commits", Class::Securable),
    ("/api/v1/w/{ws}/context", Class::Workspace),
    ("/api/v1/w/{ws}/tables/{id}/stats", Class::Securable),
    ("/api/v1/w/{ws}/tables/{id}/health", Class::Securable),
    ("/api/v1/w/{ws}/tables/{id}/maintenance", Class::Securable),
    ("/api/v1/w/{ws}/maintenance", Class::Workspace),
    ("/api/v1/w/{ws}/alert-events", Class::Workspace),
    ("/api/v1/w/{ws}/branches", Class::Workspace),
    ("/api/v1/w/{ws}/branches/{branch}", Class::Securable),
    ("/api/v1/w/{ws}/connections", Class::Workspace),
    ("/api/v1/w/{ws}/cdc/slots", Class::Workspace),
    ("/api/v1/w/{ws}/connections/{con}", Class::Securable),
    (
        "/api/v1/w/{ws}/connections/{con}/sessions",
        Class::Securable,
    ),
    ("/api/v1/w/{ws}/connectors", Class::WorkspaceFigures),
    (
        "/api/v1/w/{ws}/connectors/{kind}/manifest",
        Class::WorkspaceFigures,
    ),
    ("/api/v1/w/{ws}/storage-credentials", Class::Workspace),
    ("/api/v1/w/{ws}/storage-credentials/{scr}", Class::Securable),
    ("/api/v1/w/{ws}/external-locations", Class::Workspace),
    ("/api/v1/w/{ws}/external-locations/{xlc}", Class::Securable),
];

/// A volume of `side` that its admin owns, holding one file `<org>.csv`; the volume's id.
async fn volume_with_a_file(db: &TestDb, side: &Side) -> Result<Uuid, Box<dyn Error>> {
    let (catalog, schema, volume) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (sql, binds) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
            vec![side.org, side.ws, catalog, side.admin],
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
            vec![side.org, side.ws, schema, catalog, side.admin],
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
            vec![side.org, side.ws, volume, schema, side.admin],
        ),
        (
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
            vec![side.org, side.ws, volume, side.admin],
        ),
        (
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
             head_object, head_written_by, size) \
             VALUES ($1, $2, gen_random_uuid(), $3, $1::text || '.csv', $1, 1, 'w/v/1/f', $4, 1)",
            vec![side.org, side.ws, volume, side.admin],
        ),
        // An open upload of that file by the side's admin; its handle has the volume's id.
        (
            "INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, created_by, \
             if_version, principal_kind, staging_key, expires_at, upload_id, upload_size, upload_part_sizes, upload_part_sha256) \
             SELECT $1, $2, $3, id, $4, $4, version_token, 'person', \
             concat('o/', $1::text, '/w/', $2::text, '/v/', $3::text, '/.staging/', $3::text), \
             clock_timestamp() + interval '1 hour', '1-1', 1, ARRAY[1::bigint], ARRAY['x'] \
             FROM volume_files WHERE volume_id = $3",
            vec![side.org, side.ws, volume, side.admin],
        ),
    ] {
        exec(db, side.org, Some(side.ws), sql, &binds).await?;
    }
    Ok(volume)
}

/// The files of a volume, over the access check `serve` uses: the other organization's volume answers as an absent
/// one does, under its own workspace and under the caller's, to a list, a read, a delete, an upload's start, the read
/// of an open upload, a restore and the asking of a storage key.
#[tokio::test]
async fn the_other_organizations_volume_files_are_absent() -> TestResult {
    let mut w = world().await?;
    let tested = classes().filter(|(_, c)| *c == Class::VolumeFiles).count();
    assert_eq!(tested, 4, "the volume file GETs served");
    let api = AuthApi::new(w.db.store.clone(), "krishiv.example.com", "0.1.0");
    let table = RouteTable::new(volume_routes::entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(PublicCheck::new(&w.db.store)))
        .idempotency(Idempotency::new(w.db.store.clone(), Arc::new(SystemClock)))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    // Nothing here reaches the store: a folder gives no URL of a file that is there (`409`).
    let backend = Arc::new(FolderBackend::new("/nonexistent/krishiv-isolation"));
    let files = Files::new(
        w.db.store.clone(),
        backend,
        Arc::new(platformd::volume_access::PublicCheck::new(&w.db.store)),
    );
    w.app = mount_files(router, &files)?.finish(api, FrameConfig::default())?;

    let volumes = [
        volume_with_a_file(&w.db, &w.a).await?,
        volume_with_a_file(&w.db, &w.b).await?,
    ];
    for ((me, other), (mine, theirs)) in w
        .pairs()
        .into_iter()
        .zip([(volumes[0], volumes[1]), (volumes[1], volumes[0])])
    {
        let files = |ws: &Side, volume: Uuid| {
            format!(
                "/api/v1/w/{}/volumes/{}/files",
                ws.ws_id(),
                VolumeId::from_uuid(volume)
            )
        };
        let (status, own) = w.send(me, "GET", &files(me, mine), None).await?;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_own_only(&own, me, other, "the caller's files");
        let name = format!("{}.csv", me.org);
        let (status, own) = w
            .send(me, "GET", &format!("{}/{name}", files(me, mine)), None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "the file is there: {own}");
        let upload_of = |volume: Uuid| format!("uploads/{}", FileWriteHandleId::from_uuid(volume));
        let uri = files(me, mine).replace("/files", &format!("/{}", upload_of(mine)));
        let (status, own) = w.send(me, "GET", &uri, None).await?;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "the upload is there, its parts are not: {own}"
        );

        let name = format!("{}.csv", other.org);
        let upload = json!({"path": "a.csv", "size": 1,
            "parts": [{"number": 1, "size": 1, "sha256": checksum::full_sha256(b"1")}]});
        let restore = json!({"version": "s1", "if_version": other.org});
        let key = |mode: &str| json!({"prefix": "", "mode": mode});
        for (method, rest, body) in [
            ("GET", String::new(), None),
            ("GET", format!("/{name}"), None),
            ("GET", format!("/{name}/versions"), None),
            ("GET", format!("/{name}/versions?deleted=true"), None),
            ("GET", format!("/../{}", upload_of(theirs)), None),
            ("DELETE", format!("/{name}?if_version={}", other.org), None),
            ("POST", ":upload".to_owned(), Some(upload)),
            ("POST", format!("/{name}:restore"), Some(restore)),
            ("POST", "/..:credentials".to_owned(), Some(key("read"))),
            (
                "POST",
                "/..:credentials".to_owned(),
                Some(key("write_files")),
            ),
        ] {
            let mut shapes = Vec::new();
            for (ws, volume) in [(other, theirs), (me, theirs), (me, Uuid::new_v4())] {
                let uri = format!("{}{rest}", files(ws, volume))
                    .replace("/files/../", "/")
                    .replace("/files/..:", ":");
                let (status, answer) = w.send(me, method, &uri, body.clone()).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
                shapes.push(error_shape(&answer));
            }
            assert!(
                shapes.iter().all(|s| *s == shapes[0]),
                "{method}: {shapes:?}"
            );
        }
        let mut tx = w.db.store.workspace(other.org, other.ws).await?;
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM volume_files WHERE volume_id = $1 AND deleted_at IS NULL",
        )
        .bind(theirs)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(live, 1, "the other side's file is untouched");
    }
    Ok(())
}

/// Each `GET` of a securable answers the caller's own in its own workspace. The other organization's is absent by its id
/// in the caller's workspace, and by id and name in its own, with the body an absent id gets; a `PATCH` too.
#[tokio::test]
async fn the_other_organizations_securables_are_absent() -> TestResult {
    let w = world().await?;
    let paths: Vec<&str> = public_gets()
        .iter()
        .map(|e| e.path)
        .filter(|p| classes().any(|(q, c)| p == q && *c == Class::Securable))
        .collect();
    assert_eq!(paths.len(), 16, "the securables' GETs served");
    let uri = |path: &str,
               ws: &str,
               [
        catalog,
        schema,
        table,
        branch,
        connection,
        credential,
        location,
    ]: [Uuid; 7]| {
        let uri = path
            .replace("{ws}", ws)
            .replace("{cat}", &catalog.to_string())
            .replace("{sch}", &schema.to_string())
            .replace("{id}", &table.to_string())
            .replace("{branch}", &BranchId::from_uuid(branch).to_string())
            .replace("{con}", &ConnectionId::from_uuid(connection).to_string())
            .replace(
                "{scr}",
                &StorageCredentialId::from_uuid(credential).to_string(),
            )
            .replace(
                "{xlc}",
                &ExternalLocationId::from_uuid(location).to_string(),
            );
        if path.ends_with("/lookup") {
            format!("{uri}?name=main.sales.orders")
        } else if path.ends_with("/search") {
            format!("{uri}?q=main.sales.orders")
        } else {
            uri
        }
    };
    let ids = |s: &Side| {
        [
            s.catalog,
            s.schema,
            s.table,
            s.branch,
            s.connection,
            s.storage_credential,
            s.location,
        ]
    };
    for (me, other) in w.pairs() {
        for path in &paths {
            let own = uri(path, &me.ws_id(), ids(me));
            let (status, answer) = w.send(me, "GET", &own, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {own}: {answer}");
            if NAMES_NO_OBJECT.contains(path) {
                assert_own_figures(path, &answer, me, other, &format!("GET {own}"));
            } else {
                assert_own_only(&answer, me, other, &format!("GET {own}"));
            }

            let none = [(); 7].map(|()| Uuid::new_v4());
            let absent = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
            let (status, gone) = w.send(me, "GET", &uri(path, &absent, none), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {path} absent: {gone}");
            let mut theirs = vec![uri(path, &other.ws_id(), ids(other))];
            // A lookup and a search name no id: in the caller's workspace the name is the caller's own.
            if !path.ends_with("/lookup") && !path.ends_with("/search") {
                theirs.push(uri(path, &me.ws_id(), ids(other)));
                theirs.push(uri(path, &me.ws_id(), none));
            }
            for uri in theirs {
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}: {answer}");
                assert_eq!(error_shape(&answer), error_shape(&gone), "GET {uri}");
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            }
        }
        for ws in [me.ws_id(), other.ws_id()] {
            let uri = format!("/api/v1/w/{ws}/objects/{}", other.table);
            let body = json!({"comment": "not yours"});
            let (status, answer) = w.send(me, "PATCH", &uri, Some(body)).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "PATCH {uri}: {answer}");
            let branch = BranchId::from_uuid(other.branch);
            let uri = format!("/api/v1/w/{ws}/branches/{branch}");
            let (status, answer) = w.send(me, "DELETE", &uri, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "DELETE {uri}: {answer}");
            let connection = ConnectionId::from_uuid(other.connection);
            let credential = StorageCredentialId::from_uuid(other.storage_credential);
            let location = ExternalLocationId::from_uuid(other.location);
            for uri in [
                format!("/api/v1/w/{ws}/connections/{connection}"),
                format!("/api/v1/w/{ws}/storage-credentials/{credential}"),
                format!("/api/v1/w/{ws}/external-locations/{location}"),
            ] {
                for (method, body) in [("PATCH", Some(json!({"name": "mine"}))), ("DELETE", None)] {
                    let (status, answer) = w.send(me, method, &uri, body).await?;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                }
            }
        }
    }
    for s in [&w.a, &w.b] {
        let uri = format!("/api/v1/w/{}/objects/{}", s.ws_id(), s.table);
        let (_, answer) = w.send(s, "GET", &uri, None).await?;
        assert_eq!(
            (&answer["comment"], &answer["version"]),
            (&Value::Null, &json!(1))
        );
    }
    Ok(())
}

/// The tables a database shows by name are told from its catalog: the caller's own catalog is found (this suite's is a
/// managed one, which has no such tables, so the answer is a `400`), and the other organization's is absent by its id in
/// either workspace, with the body an absent id gets. `connection_routes`' `another_workspaces_database_is_absent` asks
/// for a real database's.
#[tokio::test]
async fn the_other_organizations_databases_are_absent() -> TestResult {
    let w = world().await?;
    let paths: Vec<&str> = public_gets()
        .iter()
        .map(|e| e.path)
        .filter(|p| classes().any(|(q, c)| p == q && *c == Class::ForeignDatabase))
        .collect();
    assert_eq!(paths.len(), 2, "the databases' GETs served");
    let uri = |path: &str, ws: &str, catalog: Uuid| {
        path.replace("{ws}", ws)
            .replace("{cat}", &catalog.to_string())
            .replace("{sch}", "sales")
            .replace("{tbl}", "orders")
    };
    for (me, other) in w.pairs() {
        for path in &paths {
            let own = uri(path, &me.ws_id(), me.catalog);
            let (status, answer) = w.send(me, "GET", &own, None).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "GET {own}: {answer}");
            assert!(leaks(&answer, other).is_empty(), "GET {own}: {answer}");

            let none = uri(path, &me.ws_id(), Uuid::new_v4());
            let (status, gone) = w.send(me, "GET", &none, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {none}: {gone}");
            for ws in [me.ws_id(), other.ws_id()] {
                let uri = uri(path, &ws, other.catalog);
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}: {answer}");
                assert_eq!(error_shape(&answer), error_shape(&gone), "GET {uri}");
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            }
        }
    }
    Ok(())
}
