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
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::decision::{Kind as NodeKind, Node, Outcome, Verb as AccessVerb};
use krishiv_platform_access::read::{Read, read_workspace_in};
use krishiv_platform_api::access::AccessCheck as _;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::sandboxes::KEEP_EVERY;
use krishiv_platform_api::{Caller, new_support_id};
use krishiv_platform_catalog::names::name_key;
use krishiv_platform_catalog::volumes::api::FileEntry;
use krishiv_platform_catalog::volumes::commit_read::{CommitError, Target, commit_open};
use krishiv_platform_catalog::volumes::handles::{self, Cut, HandleError, void_older_generations};
use krishiv_platform_catalog::volumes::path::FilePath;
use krishiv_platform_catalog::volumes::route::Files as VolumeFiles;
use krishiv_platform_computes::compute_api;
use krishiv_platform_computes::home::DEFAULT_COMPUTE;
use krishiv_platform_ext::storage::{
    AccessMode, Caller as KeyCaller, KeyRequest, Prefix, StorageBackend, StorageError,
};
use krishiv_platform_identity::compute_token::SignerSlot;
use krishiv_platform_identity::signer::{NotebookTicket, Signer};
use krishiv_platform_kernel_relay::{KeyList, Right, Subject, TicketKeys};
use krishiv_platform_notebooks::seams::{
    ComputeFacts, ComputePick, Computes, Contents, ContentsRead, FileFacts, Files, Presented, Save,
    SaveHandle, SeamFuture, TicketClaims, TicketMint, TicketSubject, Upload, UploadUrl,
};
use krishiv_platform_notebooks::shapes::NotebookWriter;
use krishiv_platform_notebooks::{MAX_SAVE_BYTES, Notebooks};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    ApiError, ErrorCode, PersonId, PlatformId as _, ServicePrincipalId, VolumeId, WorkspaceId,
};
use uuid::Uuid;

use crate::git_mount::OwnCopies;
use crate::job_container::SandboxSlot;
use crate::log_text::error_text;
use crate::sandbox_loop::SandboxSettings;
use crate::serve::log;
use crate::volume_access::PublicCheck;

/// `notebooks`, running its kernels in the sandboxes of `slot` where `settings` have an image for them.
pub(crate) fn with_kernels(
    notebooks: Notebooks,
    settings: Option<&SandboxSettings>,
    slot: &SandboxSlot,
) -> Notebooks {
    match settings.and_then(SandboxSettings::kernel_image) {
        Some(image) => notebooks.with_kernels(Arc::new(slot.clone()), image),
        None => notebooks,
    }
}

/// Looks at the starting kernels often and keeps every live one each [`KEEP_EVERY`], until `stop`.
pub(crate) async fn keep_kernels(notebooks: Notebooks, stop: impl Future<Output = ()> + Send) {
    let mut stop = std::pin::pin!(stop);
    let mut kept: Option<tokio::time::Instant> = None;
    loop {
        let all = kept.is_none_or(|at| at.elapsed() >= KEEP_EVERY);
        if all {
            kept = Some(tokio::time::Instant::now());
        }
        if let Err(e) = notebooks.keep_kernels(all).await {
            log("notebook_kernels_failed", &error_text(&e));
        }
        tokio::select! {
            () = &mut stop => return,
            () = tokio::time::sleep(KERNEL_TICK) => {}
        }
    }
}

/// How soon a starting kernel is seen to run.
const KERNEL_TICK: Duration = Duration::from_secs(2);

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

/// What the notebook routes answer of `found`, which was looked up where `file` was.
fn contents(
    file: &FileFacts,
    found: FileEntry,
    url: Option<String>,
    etag: Option<String>,
) -> Result<ContentsRead, ApiError> {
    // Another file may have taken the path since it was looked up.
    if found.file_id.as_uuid() != file.id {
        return Err(ApiError::not_found());
    }
    Ok(ContentsRead {
        url,
        etag,
        path: found.path,
        size: found.size,
        version: found.version.to_string(),
        modified_at: found.modified_at,
        modified_by: found.modified_by.and_then(|who| {
            Some(NotebookWriter {
                id: who.id.to_string(),
                name: who.name?,
            })
        }),
    })
}

/// A notebook's bytes out of the volumes' store, as a download of the file.
struct VolumeContents<B> {
    store: Store,
    backend: Arc<B>,
    files: VolumeFiles<B>,
}

/// The notebook bytes held by `backend`, over the access check the volumes' own routes have.
pub(crate) fn notebook_contents<B: StorageBackend + 'static>(
    store: &Store,
    backend: &Arc<B>,
) -> Arc<dyn Contents> {
    Arc::new(VolumeContents {
        store: store.clone(),
        backend: Arc::clone(backend),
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
    fn cut_save<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        save: Save<'a>,
    ) -> SeamFuture<'a, SaveHandle> {
        Box::pin(cut_save(tx, caller, save))
    }

    fn upload_url<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        handle: &'a SaveHandle,
        upload: Upload<'a>,
    ) -> SeamFuture<'a, UploadUrl> {
        Box::pin(async move {
            let kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
                .bind(caller.principal_id)
                .fetch_one(&mut *self.tx(caller, workspace).await?)
                .await
                .map_err(database)?;
            let principal_id = if kind == "person" {
                PersonId::from_uuid(caller.principal_id).to_string()
            } else {
                ServicePrincipalId::from_uuid(caller.principal_id).to_string()
            };
            let key = Prefix::key(&handle.staging_key).map_err(|e| no_url(&e))?;
            let request = KeyRequest {
                org_id: caller.org_id.to_string(),
                workspace_id: workspace.to_string(),
                principal_id,
                object_id: VolumeId::from_uuid(file.volume).to_string(),
                prefix: key.clone(),
                mode: AccessMode::Write,
                caller: KeyCaller::Client,
                member_id: None,
                support_id: new_support_id().to_string(),
            };
            let url = self
                .backend
                .put_url(
                    &request,
                    &key,
                    upload.size,
                    upload.checksum_sha256,
                    upload.seconds,
                )
                .await
                .map_err(|e| no_url(&e))?;
            Ok(UploadUrl {
                url: url.url,
                headers: url.headers,
            })
        })
    }

    fn commit_save<'a>(
        &'a self,
        caller: &'a Caller,
        workspace: Uuid,
        file: &'a FileFacts,
        handle: Uuid,
    ) -> SeamFuture<'a, (TenantTx, Uuid)> {
        Box::pin(async move {
            // Only a notebook save of this person: an upload, a Git write and another person's handle are not.
            let ours: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM file_write_handles WHERE id = $1 AND file_id = $2 \
                 AND principal_id = $3 AND presence_generation IS NOT NULL AND upload_id IS NULL)",
            )
            .bind(handle)
            .bind(file.id)
            .bind(caller.principal_id)
            .fetch_one(&mut *self.tx(caller, workspace).await?)
            .await
            .map_err(database)?;
            if !ours {
                return Err(ApiError::not_found());
            }
            let at = Target {
                org_id: caller.org_id,
                workspace_id: workspace,
                file_id: file.id,
                handle_id: handle,
            };
            let (tx, committed) =
                commit_open(&self.store, &*self.backend, &at, Some(MAX_SAVE_BYTES))
                    .await
                    .map_err(not_saved)?;
            Ok((tx, committed.version_token))
        })
    }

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
            let (read, etag) = self
                .files
                .download(
                    *caller,
                    workspace,
                    file.volume,
                    &path,
                    seconds,
                    Some(file.id),
                    recorder,
                )
                .await?;
            contents(file, read.file, Some(read.url), etag)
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
            let found = self
                .files
                .current(*caller, workspace, file.volume, &path)
                .await?;
            contents(file, found, None, None)
        })
    }
}

impl<B> VolumeContents<B> {
    async fn tx(&self, caller: &Caller, workspace: Uuid) -> Result<TenantTx, ApiError> {
        self.store
            .workspace(caller.org_id, workspace)
            .await
            .map_err(|e| failure(&e))
    }
}

/// A handle for one save, in `tx`.
async fn cut_save(
    tx: &mut TenantTx,
    caller: &Caller,
    save: Save<'_>,
) -> Result<SaveHandle, ApiError> {
    // Every save keeps its version but those within a minute of one this person kept.
    let replace_head: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM file_write_handles WHERE file_id = $1 AND principal_id = $2 \
         AND state = 'committed' AND NOT replace_head AND ended_at > clock_timestamp() - interval '60 seconds')",
    )
    .bind(save.file.id)
    .bind(caller.principal_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(database)?;
    let path: Option<String> = sqlx::query_scalar(
        "SELECT path FROM volume_files WHERE id = $1 AND volume_id = $2 AND deleted_at IS NULL",
    )
    .bind(save.file.id)
    .bind(save.file.volume)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database)?;
    let path =
        FilePath::new(&path.ok_or_else(ApiError::not_found)?).map_err(|_| ApiError::not_found())?;
    let handle = handles::cut(
        tx,
        &Cut {
            volume_id: save.file.volume,
            path: &path,
            principal_id: caller.principal_id,
            if_version: Some(save.base),
            replace_head,
            lifetime: Duration::from_secs(save.seconds.into()),
        },
    )
    .await
    .map_err(|e| not_saved(e.into()))?;
    sqlx::query("UPDATE file_write_handles SET presence_generation = $2 WHERE id = $1")
        .bind(handle.id)
        .bind(save.generation)
        .execute(&mut **tx)
        .await
        .map_err(database)?;
    Ok(SaveHandle {
        id: handle.id,
        staging_key: handle.staging_key,
    })
}

/// A refused cut or commit of a save.
fn not_saved(error: CommitError) -> ApiError {
    let conflict = |message: &str, class: &'static str| {
        ApiError::new(ErrorCode::Conflict, message).with_class(class, None)
    };
    match error {
        CommitError::Handle(HandleError::Changed) => conflict(
            "The notebook was changed by another save.",
            "KRISHIV_NOTEBOOK_CHANGED",
        ),
        CommitError::Handle(HandleError::Ended) => conflict(
            "This save took too long or was replaced. Save again.",
            "KRISHIV_FILE_HANDLE_ENDED",
        ),
        CommitError::HandleEmpty => ApiError::new(
            ErrorCode::NotReady,
            "The notebook's bytes are not in the store yet.",
        )
        .with_class("KRISHIV_FILE_HANDLE_EMPTY", None),
        CommitError::Handle(HandleError::Absent) => ApiError::not_found(),
        CommitError::Handle(HandleError::OverQuota(e)) => {
            ApiError::new(ErrorCode::QuotaExceeded, e.to_string())
        }
        CommitError::TooLarge { .. } => {
            ApiError::new(ErrorCode::InvalidRequest, "The notebook is too large.")
        }
        CommitError::Store(e) => failure(&e),
        CommitError::Handle(HandleError::Store(e)) => database(e),
        other => ApiError::new(
            ErrorCode::Internal,
            "This did not finish. Try again. If it keeps happening, send the support id to your admin.",
        )
        .with_cause(other.class().unwrap_or("a save was not stored")),
    }
}

fn no_url(_: &StorageError) -> ApiError {
    ApiError::new(
        ErrorCode::NotReady,
        "This install's file storage cannot take this save.",
    )
    .with_cause("the storage gave no upload URL")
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

    fn save_open<'a>(&'a self, tx: &'a mut TenantTx, handle: Uuid) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM file_write_handles WHERE id = $1 AND state = 'open')",
            )
            .bind(handle)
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
            generation: ticket.generation.filter(|_| ticket.right == Right::Edit),
            run: ticket.right == Right::Run,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use krishiv_platform_ext::storage::folder::FolderBackend;
    use krishiv_platform_notebooks::shapes::TicketRight;
    use krishiv_platform_testkit::TestDb;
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
                generation: None,
                run: false,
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
        let run = mint.verify(&kernel, now)?;
        assert_eq!((run.file, run.run), (file, true), "every right reads");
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

    /// A volume with one file, `a.ipynb`, and a member who saves it.
    async fn saved_file(
        store: &Store,
    ) -> Result<(Caller, Uuid, FileFacts, Uuid), Box<dyn std::error::Error>> {
        let [org, ws, person, catalog, schema, volume, file, base] =
            std::array::from_fn(|_| Uuid::new_v4());
        let label = format!("l{}", org.simple());
        let mut tx = store.organization(org).await?;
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
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', 'ann', 'ann', 'ann@example.com', 'ann@example.com')",
        )
        .bind(org)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = store.workspace(org, ws).await?;
        for (sql, id, parent) in [
            (
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
                 SELECT $1, $2, $3, 'nb', 'nb', 'managed', $5, $5 WHERE $4::uuid IS NOT NULL",
                catalog,
                ws,
            ),
            (
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
                 VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
                schema,
                catalog,
            ),
            (
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                 created_by) VALUES ($1, $2, $3, $4, 'volume', 'volume', 'notes', 'notes', $5, $5)",
                volume,
                schema,
            ),
            (
                "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
                 SELECT $1, $2, $3, 'managed', 'o/' || $1::text || '/w/' || $2::text || '/v/' || $3::text || '/', \
                 true, $5 WHERE $4::uuid IS NOT NULL",
                volume,
                schema,
            ),
        ] {
            sqlx::query(sql)
                .bind(org)
                .bind(ws)
                .bind(id)
                .bind(parent)
                .bind(person)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
             head_object, size, created_by) VALUES ($1, $2, $3, $4, 'a.ipynb', $5, 1, 'w/v/1/a', 2, $6)",
        )
        .bind(org)
        .bind(ws)
        .bind(file)
        .bind(volume)
        .bind(base)
        .bind(person)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let caller = Caller {
            org_id: org,
            principal_id: person,
        };
        let facts = FileFacts {
            id: file,
            volume,
            path: "/Volumes/nb/s/notes/a.ipynb".to_owned(),
            volume_name: "nb.s.notes".to_owned(),
            may_write: true,
        };
        Ok((caller, ws, facts, base))
    }

    #[tokio::test]
    async fn a_save_replaces_its_base_and_no_other() -> Result<(), Box<dyn std::error::Error>> {
        let db = TestDb::new().await?;
        let dir = tempfile::tempdir()?;
        let backend = Arc::new(FolderBackend::new(dir.path()));
        let contents = notebook_contents(&db.store, &backend);
        let (caller, ws, file, base) = saved_file(&db.store).await?;
        let cut = |base: Uuid| {
            let (contents, caller, file, store) = (&contents, &caller, &file, &db.store);
            async move {
                let mut tx = store.workspace(caller.org_id, ws).await?;
                let save = Save {
                    file,
                    base,
                    generation: 1,
                    seconds: 300,
                };
                let handle = contents.cut_save(&mut tx, caller, save).await?;
                tx.commit().await?;
                Ok::<_, Box<dyn std::error::Error>>(handle)
            }
        };
        // What the client's `PUT` to the upload URL writes: a folder store gives no such URL.
        let put = |handle: SaveHandle| {
            let (backend, caller) = (&backend, &caller);
            async move {
                let key = Prefix::key(&handle.staging_key)?;
                let request = KeyRequest {
                    org_id: caller.org_id.to_string(),
                    workspace_id: ws.to_string(),
                    principal_id: PersonId::from_uuid(caller.principal_id).to_string(),
                    object_id: VolumeId::from_uuid(file.volume).to_string(),
                    prefix: key.clone(),
                    mode: AccessMode::Write,
                    caller: KeyCaller::Client,
                    member_id: None,
                    support_id: new_support_id().to_string(),
                };
                let upload = backend.start_upload(&request, &key).await?;
                let part = backend
                    .put_part(&request, &key, &upload, 1, b"{}".to_vec())
                    .await?;
                backend
                    .complete_upload(&request, &key, &upload, &[part])
                    .await?;
                Ok::<_, Box<dyn std::error::Error>>(handle.id)
            }
        };

        let first = put(cut(base).await?).await?;
        let stranger = Caller {
            org_id: caller.org_id,
            principal_id: Uuid::new_v4(),
        };
        let other = contents.commit_save(&stranger, ws, &file, first).await;
        assert_eq!(other.err().map(|e| e.code()), Some(ErrorCode::NotFound));
        let (tx, second) = contents.commit_save(&caller, ws, &file, first).await?;
        tx.commit().await?;
        assert_ne!(second, base);

        // The first version is the head no more: no handle is cut over it.
        let stale = cut(base).await.err().map(|e| e.downcast::<ApiError>());
        assert!(
            matches!(&stale, Some(Ok(e)) if e.code() == ErrorCode::Conflict),
            "{stale:?}"
        );

        // A second save within the minute replaces the head the first one kept.
        let handle = put(cut(second).await?).await?;
        let (mut tx, _) = contents.commit_save(&caller, ws, &file, handle).await?;
        let replaced: bool =
            sqlx::query_scalar("SELECT replace_head FROM file_write_handles WHERE id = $1")
                .bind(handle)
                .fetch_one(&mut *tx)
                .await?;
        assert!(replaced);
        Ok(())
    }
}
