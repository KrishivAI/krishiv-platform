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
use std::sync::Arc;
use std::time::SystemTime;

use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Kind as NodeKind, Node, Outcome, Verb as AccessVerb};
use krishiv_platform_access::read::{Read, read_workspace_in};
use krishiv_platform_api::Caller;
use krishiv_platform_api::access::AccessCheck as _;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_catalog::names::name_key;
use krishiv_platform_catalog::volumes::FilePath;
use krishiv_platform_catalog::volumes::files::find;
use krishiv_platform_catalog::volumes::handles::void_older_generations;
use krishiv_platform_catalog::volumes::route::Files as VolumeFiles;
use krishiv_platform_computes::compute_api;
use krishiv_platform_computes::home::DEFAULT_COMPUTE;
use krishiv_platform_ext::storage::StorageBackend;
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::{NotebookTicket, Signer};
use krishiv_platform_kernel_relay::{KeyList, Subject, TicketKeys};
use krishiv_platform_notebooks::Notebooks;
use krishiv_platform_notebooks::seams::{
    ComputeFacts, ComputePick, Computes, Contents, ContentsRead, FileFacts, Files, Presented,
    SeamFuture, TicketClaims, TicketMint, TicketSubject,
};
use krishiv_platform_notebooks::shapes::NotebookWriter;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId as _, WorkspaceId};
use uuid::Uuid;

use crate::git_mount::OwnCopies;
use crate::volume_access::PublicCheck;

/// The notebook routes' state over this process's modules.
pub(crate) fn notebooks(store: &Store, signer: SignerSlot) -> Notebooks {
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
        Arc::new(SignerMint(signer)),
        Arc::new(SystemClock),
    )
}

/// A notebook's bytes out of the volumes' store, as a download of the file.
struct VolumeContents<B> {
    store: Store,
    files: VolumeFiles<B>,
}

/// The notebook bytes held by `backend`, over the access check the volumes' own routes have.
pub(crate) fn notebook_contents<B: StorageBackend + 'static>(
    store: &Store,
    backend: &Arc<B>,
) -> Arc<dyn Contents> {
    Arc::new(VolumeContents {
        store: store.clone(),
        files: VolumeFiles::new(
            store.clone(),
            Arc::clone(backend),
            Arc::new(PublicCheck::new(store)),
        ),
    })
}

impl<B: StorageBackend + 'static> VolumeContents<B> {
    /// Where the live file is in the volume `file` was found in.
    async fn path_in_volume(
        &self,
        caller: &Caller,
        workspace: Uuid,
        file: &FileFacts,
    ) -> Result<String, ApiError> {
        let mut tx = self
            .store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(|e| failure(&e))?;
        let found: Option<String> = sqlx::query_scalar(
            "SELECT path FROM volume_files WHERE org_id = $1 AND workspace_id = $2 \
             AND id = $3 AND volume_id = $4 AND version_seq > 0 AND deleted_at IS NULL",
        )
        .bind(caller.org_id)
        .bind(workspace)
        .bind(file.id)
        .bind(file.volume)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?;
        tx.commit().await.map_err(|e| failure(&e))?;
        found.ok_or_else(ApiError::not_found)
    }
}

impl<B: StorageBackend + 'static> Contents for VolumeContents<B> {
    fn read_url<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        seconds: u32,
        recorder: &'a Recorder,
    ) -> SeamFuture<'a, ContentsRead> {
        Box::pin(async move {
            let path = self.path_in_volume(caller, workspace, file).await?;
            let read = self
                .files
                .download(*caller, workspace, file.volume, &path, seconds, recorder)
                .await?;
            // Another file may have taken the path since it was looked up.
            if read.file.file_id.as_uuid() != file.id {
                return Err(ApiError::not_found());
            }
            Ok(ContentsRead {
                url: Some(read.url),
                path: read.file.path,
                size: read.file.size,
                version: read.file.version.to_string(),
                modified_at: read.file.modified_at,
                modified_by: read.file.modified_by.and_then(|who| {
                    Some(NotebookWriter {
                        id: who.id.to_string(),
                        name: who.name?,
                    })
                }),
            })
        })
    }

    fn current<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
    ) -> SeamFuture<'a, ContentsRead> {
        Box::pin(async move {
            let path = self.path_in_volume(caller, workspace, file).await?;
            let path = FilePath::new(&path).map_err(|_| ApiError::not_found())?;
            let mut tx = self
                .store
                .workspace(caller.org_id, workspace)
                .await
                .map_err(|e| failure(&e))?;
            let found = find(&mut tx, file.volume, &path).await.map_err(database)?;
            tx.commit().await.map_err(|e| failure(&e))?;
            // Another file may have taken the path since it was looked up.
            let found = found
                .filter(|found| found.file_id == file.id)
                .ok_or_else(ApiError::not_found)?;
            Ok(ContentsRead {
                url: None,
                path: found.path,
                size: u64::try_from(found.size).unwrap_or(0),
                version: found.version_token.to_string(),
                modified_at: found.modified_at.to_string(),
                modified_by: None,
            })
        })
    }
}

fn failure(e: &StoreError) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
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
                        volume: row.volume_id,
                        path: row.full_path(),
                        volume_name: format!(
                            "{}.{}.{}",
                            row.catalog_name, row.schema_name, row.volume_name
                        ),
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
struct SignerMint(SignerSlot);

impl SignerMint {
    fn signer(&self) -> Result<Arc<Signer>, ApiError> {
        self.0.get().ok_or_else(|| {
            ApiError::new(
                ErrorCode::Unavailable,
                "Notebooks are still starting. Try again in a few seconds.",
            )
        })
    }
}

fn unsigned(cause: &'static str) -> ApiError {
    ApiError::new(
        ErrorCode::Internal,
        "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
    )
    .with_cause(cause)
}

impl TicketMint for SignerMint {
    fn mint(&self, claims: &TicketClaims) -> Result<String, ApiError> {
        let (file_id, git_copy_id) = match claims.subject {
            TicketSubject::File(file) => (Some(file), None),
            TicketSubject::GitCopy(copy) => (None, Some(copy)),
        };
        self.signer()?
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
            .map_err(|_| unsigned("the notebook ticket could not be signed"))
    }

    fn key_set(&self) -> Result<String, ApiError> {
        self.signer()?
            .jwks()
            .map_err(|_| unsigned("the notebook ticket keys could not be written"))
    }

    fn verify(&self, ticket: &str, now: Timestamp) -> Result<Presented, ApiError> {
        let list: KeyList = serde_json::from_str(&self.key_set()?)
            .map_err(|_| unsigned("the notebook ticket keys could not be read"))?;
        let keys = TicketKeys::new();
        keys.replace(&list);
        let refused = || {
            ApiError::new(
                ErrorCode::PermissionDenied,
                "The notebook ticket is not valid or has ended. Open the notebook again.",
            )
        };
        let ticket = keys
            .verify(ticket, SystemTime::from(now))
            .map_err(|_| refused())?;
        let Subject::File(file) = ticket.subject else {
            return Err(refused());
        };
        Ok(Presented {
            org: ticket.org,
            workspace: ticket.workspace,
            file,
            person: ticket.person,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_notebooks::shapes::TicketRight;
    use krishiv_platform_types::log::Cause;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_minted_ticket_verifies_until_it_ends() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let keys = |name: &str| -> Result<SignerMint, Box<dyn std::error::Error>> {
            let path = dir.path().join(name);
            std::fs::create_dir(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
            let (signer, _) = Signer::load_or_create(&path, SystemTime::now())?;
            let slot = SignerSlot::default();
            slot.put(Arc::new(signer));
            Ok(SignerMint(slot))
        };
        let (mint, other) = (keys("ours")?, keys("other")?);
        let now = Timestamp::now();
        let issued_at = now.as_second();
        let file = Uuid::new_v4();
        let claims = TicketClaims {
            org: Uuid::new_v4(),
            workspace: Uuid::new_v4(),
            subject: TicketSubject::File(file),
            person: Uuid::new_v4(),
            right: TicketRight::Read,
            kernel: None,
            generation: None,
            token: false,
            issued_at,
            expires_at: issued_at + 60,
        };
        let ticket = mint.mint(&claims)?;

        assert_eq!(
            mint.verify(&ticket, now)?,
            Presented {
                org: claims.org,
                workspace: claims.workspace,
                file,
                person: claims.person,
            }
        );
        let refused = |result: Result<Presented, ApiError>| {
            result.err().map(|error| error.code()) == Some(ErrorCode::PermissionDenied)
        };
        let later = Timestamp::from_second(issued_at + 3600)?;
        assert!(refused(mint.verify(&ticket, later)), "ended");
        assert!(refused(other.verify(&ticket, now)), "another key");
        let kernel = mint.mint(&TicketClaims {
            right: TicketRight::Run,
            kernel: Some(Uuid::new_v4()),
            ..claims
        })?;
        assert_eq!(mint.verify(&kernel, now)?.file, file, "every right reads");
        Ok(())
    }

    #[test]
    fn a_failure_says_what_to_do_and_keeps_its_cause() {
        let error = failure(&StoreError::Database(sqlx::Error::RowNotFound));
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.message(),
            "This did not finish. Try again. If it keeps happening, send the support id to your admin."
        );
        assert_eq!(
            error.cause().map(Cause::as_str),
            Some("database: no row where one was expected")
        );
    }
}
