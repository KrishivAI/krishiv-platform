// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the notebook routes ask of the other modules: a file and its rights from the catalog and the grants, a
//! compute from the role decision, and a ticket from the installation's signer.
//!
//! **Rights on a file** are `READ FILES` and `WRITE FILES` on its volume, decided over the path workspace, catalog,
//! schema, volume, as the Iceberg gate decides for a table (see `grant_gate`). The organization admin role gives
//! nothing here either: it is no data right.
//!
//! **The signer** is read by the compute loop once the install key is there, so the mint holds a slot that the loop
//! fills; a ticket asked for before that is `503 unavailable`.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, OnceLock};

use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Kind as NodeKind, Node, Outcome, Verb as AccessVerb};
use krishiv_platform_access::read::{Read, read_workspace_in};
use krishiv_platform_api::Caller;
use krishiv_platform_api::access::AccessCheck as _;
use krishiv_platform_catalog::names::name_key;
use krishiv_platform_catalog::volumes::handles::void_older_generations;
use krishiv_platform_computes::compute_api;
use krishiv_platform_computes::home::DEFAULT_COMPUTE;
use krishiv_platform_identity::signer::{NotebookTicket, Signer};
use krishiv_platform_notebooks::Notebooks;
use krishiv_platform_notebooks::seams::{
    ComputeFacts, ComputePick, Computes, FileFacts, Files, SeamFuture, TicketClaims, TicketMint,
    TicketSubject,
};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, WorkspaceId};
use uuid::Uuid;

use crate::git_mount::OwnCopies;

/// The install's signer, once the compute loop has read it.
#[derive(Clone, Default)]
pub(crate) struct SignerSlot(Arc<OnceLock<Arc<Signer>>>);

impl SignerSlot {
    /// Keeps the signer for the tickets. Only the first one counts: the key of a process doesn't change.
    pub(crate) fn fill(&self, signer: &Arc<Signer>) {
        self.0.get_or_init(|| Arc::clone(signer));
    }
}

impl fmt::Debug for SignerSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignerSlot")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

/// The notebook routes' state over this process's modules. `computes`: whether this process runs the compute loop,
/// which fills `signer`.
pub(crate) fn notebooks(store: &Store, signer: SignerSlot, computes: bool) -> Notebooks {
    let check = RoleCheck::new(store.clone());
    Notebooks::new(
        store.clone(),
        Arc::new(check.clone()),
        Arc::new(GrantedFiles),
        Arc::new(UsableComputes {
            store: store.clone(),
            check,
        }),
        Arc::new(OwnCopies),
        Arc::new(SignerMint { signer, computes }),
        Arc::new(SystemClock),
    )
}

fn failure(e: &StoreError) -> ApiError {
    ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
        .with_cause(krishiv_platform_api::store_cause(e))
}

fn database(e: sqlx::Error) -> ApiError {
    failure(&StoreError::Database(e))
}

/// A workspace's files by the caller's grants.
struct GrantedFiles;

/// A live file with what its path's nodes need.
#[derive(sqlx::FromRow)]
struct FileRow {
    id: Uuid,
    path: String,
    catalog_id: Uuid,
    catalog_name: String,
    catalog_kind: String,
    catalog_owner: Uuid,
    schema_id: Uuid,
    schema_name: String,
    schema_owner: Uuid,
    volume_id: Uuid,
    volume_name: String,
    volume_owner: Uuid,
}

impl FileRow {
    fn nodes(&self, workspace: Uuid) -> [Node; 4] {
        let node = |kind, id: Uuid, owner| Node {
            kind,
            id: id.to_string(),
            owner,
        };
        let catalog = if self.catalog_kind == "foreign" {
            NodeKind::ForeignCatalog
        } else {
            NodeKind::Catalog
        };
        [
            node(NodeKind::Workspace, workspace, None),
            node(catalog, self.catalog_id, Some(self.catalog_owner)),
            node(NodeKind::Schema, self.schema_id, Some(self.schema_owner)),
            node(NodeKind::Volume, self.volume_id, Some(self.volume_owner)),
        ]
    }

    fn full_path(&self) -> String {
        format!(
            "/Volumes/{}/{}/{}/{}",
            self.catalog_name, self.schema_name, self.volume_name, self.path
        )
    }
}

impl Files for GrantedFiles {
    fn files<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace: Uuid,
        files: &'a [Uuid],
    ) -> SeamFuture<'a, Vec<FileFacts>> {
        Box::pin(async move {
            if files.is_empty() {
                return Ok(Vec::new());
            }
            let rows: Vec<FileRow> = sqlx::query_as(
                "SELECT f.id, f.path, c.id AS catalog_id, c.name AS catalog_name, c.kind AS catalog_kind, \
                 c.owner_id AS catalog_owner, s.id AS schema_id, s.name AS schema_name, \
                 s.owner_id AS schema_owner, o.id AS volume_id, o.name AS volume_name, o.owner_id AS volume_owner \
                 FROM volume_files f \
                 JOIN objects o ON o.org_id = f.org_id AND o.workspace_id = f.workspace_id AND o.id = f.volume_id \
                 JOIN schemas s ON s.org_id = o.org_id AND s.workspace_id = o.workspace_id AND s.id = o.schema_id \
                 JOIN catalogs c ON c.org_id = s.org_id AND c.workspace_id = s.workspace_id AND c.id = s.catalog_id \
                 WHERE f.org_id = $1 AND f.workspace_id = $2 AND f.id = ANY($3) AND f.version_seq > 0 \
                 AND f.deleted_at IS NULL AND o.kind = 'volume' AND o.state = 'live' AND o.deleted_at IS NULL \
                 AND s.deleted_at IS NULL AND c.deleted_at IS NULL",
            )
            .bind(caller.org_id)
            .bind(workspace)
            .bind(files)
            .fetch_all(&mut **tx)
            .await
            .map_err(database)?;
            if rows.is_empty() {
                return Ok(Vec::new());
            }
            let mut read = read_workspace_in(tx, workspace, caller.principal_id)
                .await
                .map_err(|e| failure(&e))?;
            read.subject.org_admin = false;
            // A page's files share few volumes, so each volume is decided once.
            let mut volumes: HashMap<Uuid, (bool, bool)> = HashMap::new();
            let mut facts = Vec::with_capacity(rows.len());
            for row in &rows {
                let (may_read, may_write) = *volumes.entry(row.volume_id).or_insert_with(|| {
                    let nodes = row.nodes(workspace);
                    (
                        allowed(&read, workspace, &nodes, AccessVerb::Read),
                        allowed(&read, workspace, &nodes, AccessVerb::Write),
                    )
                });
                if may_read {
                    facts.push(FileFacts {
                        id: row.id,
                        path: row.full_path(),
                        may_write,
                    });
                }
            }
            Ok(facts)
        })
    }

    fn void_saves<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        file: Uuid,
        generation: i64,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            void_older_generations(tx, file, generation)
                .await
                .map_err(database)?;
            Ok(())
        })
    }

    fn save_open<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        handle: Uuid,
        now: Timestamp,
    ) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM file_write_handles WHERE id = $1 AND state = 'open' \
                 AND expires_at > to_timestamp($2::double precision / 1000000))",
            )
            .bind(handle)
            .bind(now.as_microsecond())
            .fetch_one(&mut **tx)
            .await
            .map_err(database)
        })
    }
}

fn allowed(read: &Read, workspace: Uuid, nodes: &[Node], verb: AccessVerb) -> bool {
    read.decide(workspace, nodes, verb).outcome == Outcome::Allowed
}

/// The computes the caller may attach a notebook to: its role gives `USE` on the workspace's computes, the rule of
/// the compute routes (an owner without `USE` holds nothing there either).
struct UsableComputes {
    store: Store,
    check: RoleCheck,
}

impl UsableComputes {
    async fn find(
        &self,
        caller: &Caller,
        workspace: Uuid,
        pick: ComputePick<'_>,
    ) -> Result<Option<ComputeFacts>, StoreError> {
        let (id, key) = match pick {
            ComputePick::Id(id) => (Some(id), None),
            ComputePick::Name(name) => (None, Some(name_key(name))),
            ComputePick::Default => (None, Some(name_key(DEFAULT_COMPUTE))),
        };
        let mut tx = self.store.workspace(caller.org_id, workspace).await?;
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM computes \
             WHERE org_id = $1 AND workspace_id = $2 AND (id = $3 OR name_key = $4) AND deleted_at IS NULL",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(StoreError::Database)?;
        tx.commit().await?;
        Ok(found.map(|(id, name)| ComputeFacts { id, name }))
    }

    async fn may_use(&self, caller: &Caller, workspace: Uuid) -> Result<bool, ApiError> {
        let params = [(
            "ws".to_owned(),
            WorkspaceId::from_uuid(workspace).to_string(),
        )];
        match self
            .check
            .check(caller, "use", "compute", &compute_api::GET, &params)
            .await
        {
            Ok(()) => Ok(true),
            Err(e) if matches!(e.code(), ErrorCode::PermissionDenied | ErrorCode::NotFound) => {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

impl Computes for UsableComputes {
    fn compute<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        pick: ComputePick<'a>,
    ) -> SeamFuture<'a, Option<ComputeFacts>> {
        Box::pin(async move {
            if !self.may_use(caller, workspace).await? {
                return Ok(None);
            }
            self.find(caller, workspace, pick)
                .await
                .map_err(|e| failure(&e))
        })
    }
}

/// Tickets signed with the install's key.
struct SignerMint {
    signer: SignerSlot,
    /// Whether the slot is ever filled.
    computes: bool,
}

impl TicketMint for SignerMint {
    fn mint(&self, claims: &TicketClaims) -> Result<String, ApiError> {
        let Some(signer) = self.signer.0.get() else {
            let message = if self.computes {
                "Notebooks are still starting. Try again in a few seconds."
            } else {
                "Notebooks need computes, and this install has none set up. Ask whoever runs it."
            };
            return Err(ApiError::new(ErrorCode::Unavailable, message));
        };
        let (file_id, git_copy_id) = match claims.subject {
            TicketSubject::File(file) => (Some(file), None),
            TicketSubject::GitCopy(copy) => (None, Some(copy)),
        };
        signer
            .notebook_ticket(&NotebookTicket {
                person_id: claims.person,
                org_id: claims.org,
                workspace_id: claims.workspace,
                file_id,
                git_copy_id,
                right: claims.right.as_str(),
                kernel_id: claims.kernel,
                generation: claims.generation,
                client: claims.token.then_some("token"),
                issued_at: claims.issued_at,
                expires_at: claims.expires_at,
            })
            .map_err(|_| {
                ApiError::new(ErrorCode::Internal, "Something went wrong on our side.")
                    .with_cause("the notebook ticket could not be signed")
            })
    }
}
