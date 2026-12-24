// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the store's tests share: a root key held in memory, two organizations with workspaces, and secrets in them.

#![expect(
    dead_code,
    reason = "each test file is its own crate and uses a part of this one"
)]

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use krishiv_platform_ext::{Key32, RootKey, RootKeyError, RootKeyRef, Wrapped};
use krishiv_platform_secrets::{
    ActiveKey, Binding, SecretError, SecretId, SecretValue, Secrets, insert_secret, rotate_secret,
};
use krishiv_platform_testkit::TestDb;
use sqlx::PgConnection;
use tokio::sync::Notify;
use uuid::Uuid;

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

pub(crate) const INSTALL: Uuid = Uuid::from_u128(0x1157_a11e);

/// The ref of an organization that got none of its own.
pub(crate) const SHARED: &str = "double:rk_current";

/// How long a `wrapped` is, unlike the file root's: nothing may expect one length.
pub(crate) const OPAQUE_LEN: usize = 200;

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Entry {
    key_ref: String,
    aad: Vec<u8>,
    key: [u8; 32],
}

struct Pause {
    after: usize,
    reached: Arc<Notify>,
    go: Arc<Notify>,
}

/// Where an unwrap waits: `reached` tells the test it got there, `go` lets it on.
pub(crate) struct Gate {
    pub(crate) reached: Arc<Notify>,
    pub(crate) go: Arc<Notify>,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    current: HashMap<Uuid, String>,
    refused: HashSet<String>,
    down: HashSet<String>,
    pause: Option<Pause>,
    wraps: usize,
    unwraps: usize,
}

/// A root key service in memory. Clones share what they hold, as two processes share one service.
#[derive(Clone, Default)]
pub(crate) struct Root(Arc<Mutex<State>>);

impl Root {
    /// Gives `org` a root of its own from now on.
    pub(crate) fn set_current(&self, org: Uuid, key_ref: &str) {
        lock(&self.0).current.insert(org, key_ref.to_owned());
    }

    pub(crate) fn refuse(&self, key_ref: &str) {
        lock(&self.0).refused.insert(key_ref.to_owned());
    }

    pub(crate) fn take_down(&self, key_ref: &str) {
        lock(&self.0).down.insert(key_ref.to_owned());
    }

    pub(crate) fn restore(&self, key_ref: &str) {
        let mut state = lock(&self.0);
        state.refused.remove(key_ref);
        state.down.remove(key_ref);
    }

    /// Makes the unwrap after `after` more of them wait at the gate.
    pub(crate) fn pause_after(&self, after: usize) -> Gate {
        let (reached, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        lock(&self.0).pause = Some(Pause {
            after,
            reached: Arc::clone(&reached),
            go: Arc::clone(&go),
        });
        Gate { reached, go }
    }

    /// Wraps and unwraps asked so far.
    pub(crate) fn calls(&self) -> (usize, usize) {
        let state = lock(&self.0);
        (state.wraps, state.unwraps)
    }

    fn answers(state: &State, key_ref: &RootKeyRef) -> Result<(), RootKeyError> {
        if state.refused.contains(key_ref.as_str()) {
            return Err(RootKeyError::Refused {
                key_ref: key_ref.to_string(),
            });
        }
        if state.down.contains(key_ref.as_str()) {
            return Err(RootKeyError::Unavailable {
                key_ref: key_ref.to_string(),
                reason: "down".to_owned(),
            });
        }
        Ok(())
    }

    fn passes_gate(&self) -> Option<(Arc<Notify>, Arc<Notify>)> {
        let mut state = lock(&self.0);
        state.unwraps += 1;
        let pause = state.pause.as_mut()?;
        if pause.after > 0 {
            pause.after -= 1;
            return None;
        }
        state.pause.take().map(|p| (p.reached, p.go))
    }
}

impl RootKey for Root {
    fn current(&self, organization: Uuid) -> RootKeyRef {
        let text = lock(&self.0)
            .current
            .get(&organization)
            .cloned()
            .unwrap_or_else(|| SHARED.to_owned());
        root_ref(&text)
    }

    async fn wrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        key: &Key32,
    ) -> Result<Wrapped, RootKeyError> {
        let mut state = lock(&self.0);
        state.wraps += 1;
        Self::answers(&state, key_ref)?;
        let index = state.entries.len();
        state.entries.push(Entry {
            key_ref: key_ref.as_str().to_owned(),
            aad: aad.to_vec(),
            key: *key.expose(),
        });
        let mut bytes = vec![0xA5; OPAQUE_LEN];
        for (to, from) in bytes.iter_mut().zip((index as u64).to_be_bytes()) {
            *to = from;
        }
        Ok(Wrapped::new(bytes))
    }

    async fn unwrap(
        &self,
        key_ref: &RootKeyRef,
        aad: &[u8],
        wrapped: &Wrapped,
    ) -> Result<Key32, RootKeyError> {
        if let Some((reached, go)) = self.passes_gate() {
            reached.notify_one();
            go.notified().await;
        }
        let state = lock(&self.0);
        Self::answers(&state, key_ref)?;
        let not_opened = || RootKeyError::NotOpened {
            key_ref: key_ref.to_string(),
        };
        let (index, rest) = wrapped
            .as_bytes()
            .split_first_chunk::<8>()
            .ok_or_else(not_opened)?;
        if rest.len() != OPAQUE_LEN - 8 || rest.iter().any(|b| *b != 0xA5) {
            return Err(not_opened());
        }
        usize::try_from(u64::from_be_bytes(*index))
            .ok()
            .and_then(|i| state.entries.get(i))
            .filter(|e| e.key_ref == key_ref.as_str() && e.aad == aad)
            .map(|e| Key32::from_bytes(e.key))
            .ok_or_else(not_opened)
    }
}

pub(crate) fn root_ref(text: &str) -> RootKeyRef {
    #[expect(clippy::expect_used, reason = "the tests' own refs are well formed")]
    RootKeyRef::parse(text).expect("a root key ref")
}

pub(crate) fn value(text: &str) -> SecretValue {
    SecretValue::from_zeroizing(text.as_bytes().to_vec().into())
}

/// A workspace of an organization, with a schema to put secrets in.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    pub(crate) org: Uuid,
    pub(crate) ws: Uuid,
    pub(crate) by: Uuid,
    schema: Uuid,
}

pub(crate) struct Fixture {
    pub(crate) db: TestDb,
    pub(crate) root: Root,
    pub(crate) secrets: Secrets<Root>,
}

impl Fixture {
    pub(crate) async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let root = Root::default();
        let secrets = Secrets::new(root.clone(), INSTALL, db.store.clone());
        Ok(Self { db, root, secrets })
    }

    /// Another process on the same database and root: it remembers no key.
    pub(crate) fn fresh(&self) -> Secrets<Root> {
        Secrets::new(self.root.clone(), INSTALL, self.db.store.clone())
    }

    pub(crate) async fn admin(&self) -> Result<PgConnection, Box<dyn Error>> {
        Ok(self.db.connect_admin().await?)
    }

    /// A new workspace, in `org` or in a new organization.
    pub(crate) async fn place(&self, org: Option<Uuid>) -> Result<Place, Box<dyn Error>> {
        let mut admin = self.admin().await?;
        let ws = Uuid::new_v4();
        let label = format!("w{}", ws.simple());
        let id = org.unwrap_or_else(Uuid::new_v4);
        if org.is_none() {
            sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(&label)
                .execute(&mut admin)
                .await?;
        }
        let (by, catalog, schema) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let email = format!("{label}@example.com");
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(id)
        .bind(by)
        .bind(&label)
        .bind(&email)
        .execute(&mut admin)
        .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(&label)
            .execute(&mut admin)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, $3, $3, $3, 'local')",
        )
        .bind(id)
        .bind(ws)
        .bind(&label)
        .execute(&mut admin)
        .await?;
        sqlx::query(
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, role, owner_id, created_by) \
             VALUES ($1, $2, $3, 'main', 'main', 'managed', 'workspace', $4, $4)",
        )
        .bind(id)
        .bind(ws)
        .bind(catalog)
        .bind(by)
        .execute(&mut admin)
        .await?;
        sqlx::query(
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'vault', 'vault', $5, $5)",
        )
        .bind(id)
        .bind(ws)
        .bind(schema)
        .bind(catalog)
        .bind(by)
        .execute(&mut admin)
        .await?;
        Ok(Place {
            org: id,
            ws,
            by,
            schema,
        })
    }

    /// Makes a secret under the organization's active key.
    pub(crate) async fn create(
        &self,
        at: Place,
        binding: &Binding,
        text: &str,
    ) -> Result<Uuid, Box<dyn Error>> {
        let active = self.secrets.ensure_active(at.org).await?;
        self.create_under(at, &active, binding, text)
            .await?
            .ok_or_else(|| "the active key was replaced".into())
    }

    /// Makes a secret under `active`, or none when that key was replaced.
    pub(crate) async fn create_under(
        &self,
        at: Place,
        active: &ActiveKey,
        binding: &Binding,
        text: &str,
    ) -> Result<Option<Uuid>, Box<dyn Error>> {
        let mut tx = self.db.store.workspace(at.org, at.ws).await?;
        let secret = Uuid::new_v4();
        self.object(&mut tx, at, secret).await?;
        if !insert_secret(&mut tx, active, id(at, secret), binding, &value(text)).await? {
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(secret))
    }

    /// The catalog object a secret is written for, in the caller's transaction.
    pub(crate) async fn object(
        &self,
        conn: &mut PgConnection,
        at: Place,
        secret: Uuid,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
             owner_id, created_by) VALUES ($1, $2, $3, $4, 'secret', 'secret', $5, $5, $6, $6)",
        )
        .bind(at.org)
        .bind(at.ws)
        .bind(secret)
        .bind(at.schema)
        .bind(format!("s{}", secret.simple()))
        .bind(at.by)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Writes the next version of a secret under the active key and returns its number.
    pub(crate) async fn rotate(
        &self,
        at: Place,
        secret: Uuid,
        binding: &Binding,
        text: &str,
    ) -> Result<u64, Box<dyn Error>> {
        let active = self.secrets.ensure_active(at.org).await?;
        let mut tx = self.db.store.workspace(at.org, at.ws).await?;
        let version = rotate_secret(&mut tx, &active, id(at, secret), binding, &value(text))
            .await?
            .ok_or("the active key was replaced")?;
        tx.commit().await?;
        Ok(version)
    }

    /// Reads a generic secret as a process that remembers no key.
    pub(crate) async fn read(&self, at: Place, secret: Uuid) -> Result<String, SecretError> {
        read_with(&self.fresh(), at, secret).await
    }

    /// An organization key's `(state, wraps, seals, has a key)`.
    pub(crate) async fn org_key(
        &self,
        org: Uuid,
        version: i32,
    ) -> Result<(String, i64, i64, bool), Box<dyn Error>> {
        Ok(sqlx::query_as(
            "SELECT state, wraps, seals, wrapped IS NOT NULL FROM org_keys WHERE org_id = $1 AND version = $2",
        )
        .bind(org)
        .bind(version)
        .fetch_one(&mut self.admin().await?)
        .await?)
    }

    /// The organization key version a secret's current data key is wrapped under.
    pub(crate) async fn wrapped_under(&self, secret: Uuid) -> Result<i32, Box<dyn Error>> {
        Ok(sqlx::query_scalar(
            "SELECT org_key_version FROM secret_versions WHERE secret_id = $1 ORDER BY version DESC LIMIT 1",
        )
        .bind(secret)
        .fetch_one(&mut self.admin().await?)
        .await?)
    }
}

pub(crate) fn id(at: Place, secret: Uuid) -> SecretId {
    SecretId {
        workspace: at.ws,
        secret,
        by: at.by,
    }
}

pub(crate) async fn read_with(
    secrets: &Secrets<Root>,
    at: Place,
    secret: Uuid,
) -> Result<String, SecretError> {
    let value = secrets
        .resolve(at.org, at.ws, secret, &Binding::Generic)
        .await?;
    Ok(String::from_utf8_lossy(value.expose()).into_owned())
}
