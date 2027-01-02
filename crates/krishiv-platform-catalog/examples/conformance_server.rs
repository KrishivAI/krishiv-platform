// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's Iceberg REST routes on a local port, for the conformance suite (`tests/catalog-conformance/`,
//! row CT-T10). Test-only: `platformd` does not mount the router yet (it waits on the gate over the decision
//! function, ID1-6), so this stands in for it with a gate that grants every verb and one signed-in caller on
//! every request.
//!
//! It makes a fresh test database (`KRISHIV_PLATFORM_TEST_DATABASE_URL`, as the database tests do) with an
//! organization, workspace `Acme` and its catalogs `Acme`, `users` and `system`, serves the router under
//! `/iceberg` on `CONFORMANCE_ADDR` (default `127.0.0.1:0`), prints one line `listening <address>` and serves
//! until killed. The suite's warehouse is `Acme/Acme`.
//!
//! ```sh
//! cargo run -p krishiv-platform-catalog --example conformance_server
//! ```

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use axum::Extension;
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::keys::{KeyAsk, KeyFuture, StorePlace, TableKey, TableKeys};
use krishiv_platform_catalog::iceberg::routes::{IcebergState, router};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_ext::storage::VendedKey;
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use uuid::Uuid;

/// Every object is seen and every verb held: the suite tests the protocol, not access (the route tests do).
#[derive(Debug, Clone, Copy)]
struct Open;

impl View for Open {
    fn sees(&self, _object: Object<'_>) -> bool {
        true
    }

    fn may(&self, _verb: Verb, _object: Object<'_>) -> bool {
        true
    }

    fn permission_version(&self) -> i64 {
        0
    }
}

impl Gate for Open {
    fn view<'a>(&'a self, _caller: &'a Caller, _workspace_id: Uuid) -> ViewFuture<'a> {
        Box::pin(async { Ok(Some(Box::new(Open) as Box<dyn View>)) })
    }

    fn policed<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Caller,
        _: Uuid,
        _: Object<'a>,
    ) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn protected<'a>(&'a self, _: &'a mut TenantTx, _: Uuid, _: Object<'a>) -> PolicedFuture<'a> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// The commit path's other side in memory: metadata files by address, every recheck clear, no quota or owner.
/// The suite's `createTable`, `loadTable` and `updateTable` run against it, so the catalog's own steps (the
/// requirement checks, the new metadata, the pointer swap) are what it tests; storage and identity are
/// `platformd`'s and the route tests'. Data files go to `S3_ENDPOINT` from the client, never through here.
#[derive(Debug, Clone, Default)]
struct InMemory {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    keys: Option<StubKeys>,
}

/// Made-up storage keys, so the suite sees the shape of a vended key. No store accepts them, so the server offers
/// them only when `S3_ENDPOINT` is unset and no client writes data; real keys are tested in `platformd`.
#[derive(Debug, Clone, Copy)]
struct StubKeys;

impl TableKeys for StubKeys {
    fn offers(&self, _: Uuid, _: &TableRow) -> bool {
        true
    }

    fn cut<'a>(&'a self, ask: KeyAsk<'a>) -> KeyFuture<'a> {
        Box::pin(async move {
            let key = VendedKey {
                access_key_id: "conformance".to_owned(),
                secret_access_key: "conformance".to_owned(),
                session_token: Some("conformance".to_owned()),
                expires_at: Some(jiff::Timestamp::now() + jiff::SignedDuration::from_mins(15)),
            };
            let place = StorePlace {
                // A closed local port, as `run.sh` gives the client: nothing leaves the machine.
                endpoint: "http://127.0.0.1:9".to_owned(),
                region: "us-east-1".to_owned(),
            };
            TableKey::new(&ask.table.location, place, key).map(Some)
        })
    }
}

impl Commits for InMemory {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(self.clone())
    }

    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async {
            Ok(CommitFacts {
                facts: TableFacts::default(),
                writer: Writer::Client,
            })
        })
    }

    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(self.clone())
    }

    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        "s3://root/".to_owned()
    }

    fn keys(&self) -> Option<&dyn TableKeys> {
        self.keys.as_ref().map(|k| k as &dyn TableKeys)
    }
}

impl Recheck for InMemory {
    fn flags<'a>(&'a self, _: &'a mut PgConnection, _: &'a [Uuid]) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async { Ok(AdmissionFlags::default()) })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl Files for InMemory {
    fn read<'a>(&'a self, path: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            let files = self
                .files
                .lock()
                .map_err(|e| ReadError::Store(e.to_string()))?;
            files.get(path).cloned().ok_or(ReadError::Missing)
        })
    }
}

impl TableFiles for InMemory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            let mut files = self
                .files
                .lock()
                .map_err(|e| WriteError::NotWritten(e.to_string()))?;
            files.insert(path.to_owned(), bytes);
            Ok(())
        })
    }
}

/// Writes the organization, workspace `Acme` and its three catalogs; answers the caller who owns them.
async fn seed(db: &TestDb) -> Result<Caller, Box<dyn Error>> {
    let (org, ws, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
         VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
    )
    .bind(org)
    .bind(ws)
    .bind(ws.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut tx = db.store.workspace(org, ws).await?;
    for (name, kind, role) in [
        ("Acme", "managed", "workspace"),
        ("users", "managed", "users"),
        ("system", "system", "system"),
    ] {
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, gen_random_uuid(), $3, lower($3), $4, $5, $6, $6)",
        )
        .bind(org)
        .bind(ws)
        .bind(name)
        .bind(kind)
        .bind(role)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Caller {
        org_id: org,
        principal_id: owner,
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = seed(&db).await?;
    let app = router(IcebergState::new(
        db.store.clone(),
        Arc::new(Open),
        Arc::new(InMemory {
            keys: std::env::var_os("S3_ENDPOINT")
                .is_none()
                .then_some(StubKeys),
            ..InMemory::default()
        }),
    ))
    .layer(Extension(caller));
    let addr = std::env::var("CONFORMANCE_ADDR").unwrap_or_else(|_| "127.0.0.1:0".to_owned());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("listening {}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
