// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Key modes, the backend's key mode and the caller binding of isolation test 11.

/// The backend's key mode (`krishiv.platform.storage.keyMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyMode {
    /// A `file://` folder; computes see the root, no isolation between principals.
    None,
    /// One configured key for any S3-compatible store, shared by every compute.
    Static,
    /// A key per (principal, object, mode) scoped by lock 1 (AWS S3, or MinIO with STS).
    Sts,
}

/// What a key may do under its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessMode {
    /// `GetObject` and `ListBucket` under the prefix.
    Read,
    /// `read` and create-only uploads; no delete, no overwrite (tables).
    Write,
    /// `read`, writes that may overwrite, and delete (volume paths).
    WriteFiles,
    /// `read` and delete, no put (a volume path over its quota).
    DeleteFiles,
    /// The copy worker's per-version key (phase 2, ST-T15g).
    FileCopy,
    /// A restore's per-copy key (phase 2, ST-T15g).
    VersionCopy,
    /// A Git task sandbox's conflict sides (phase 2, ST-T15g).
    GitSides,
    /// Create-only puts under a table's `metadata/` folder.
    Commit,
    /// `read` and delete under one table or volume folder.
    Maintain,
    /// The volume version keeper (ST-T9).
    Keeper,
    /// The deletion job, one organization (cloud, ST-T10).
    PurgeOrg,
    /// The audited staff restore from the net (cloud).
    NetRestore,
    /// The meter mapping's confirming listing (cloud).
    PurgedCheck,
    /// Create-only puts under one load attempt's staging folder; no get, no list, no delete (a sandbox's key).
    Stage,
    /// Create-only puts under one result share's folder; no get, no list, no delete.
    ShareWrite,
    /// Gets under one result share's folder; no list, no write.
    ShareRead,
}

/// Who asks for a key (isolation test 11: each internal mode is bound to one `platformd` path).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Caller {
    /// A compute or client, through `loadCredentials` or the files API.
    Client,
    /// `platformd`'s commit path.
    CommitPath,
    /// `platformd`'s housekeeping (maintenance, orphan removal, the version keeper, deletion).
    Housekeeping,
    /// The audited staff action "restore from the net".
    StaffAction,
    /// The storage meter's mapping of unknown ids.
    MeterMapping,
    /// `platformd`'s restore, undelete, put-back, recovery create and `take` path.
    RestorePath,
    /// `platformd`'s copy worker.
    CopyWorker,
    /// The Git module on behalf of a Git task sandbox.
    GitModule,
    /// `platformd`'s ingestion path: a load attempt's staging folder, for the sandbox that writes it and the
    /// compute that reads it afterwards.
    Ingest,
    /// `platformd`'s result shares: the copy that writes a share's pages and the route that reads them. Its keys stay
    /// in `platformd`; no compute and no person gets one.
    ResultShare,
}

impl Caller {
    /// Every caller.
    pub const ALL: [Self; 10] = [
        Self::Client,
        Self::CommitPath,
        Self::Housekeeping,
        Self::StaffAction,
        Self::MeterMapping,
        Self::RestorePath,
        Self::CopyWorker,
        Self::GitModule,
        Self::Ingest,
        Self::ResultShare,
    ];
}

impl AccessMode {
    /// Every mode.1's order.
    pub const ALL: [Self; 16] = [
        Self::Read,
        Self::Write,
        Self::WriteFiles,
        Self::DeleteFiles,
        Self::FileCopy,
        Self::VersionCopy,
        Self::GitSides,
        Self::Commit,
        Self::Maintain,
        Self::Keeper,
        Self::PurgeOrg,
        Self::NetRestore,
        Self::PurgedCheck,
        Self::Stage,
        Self::ShareWrite,
        Self::ShareRead,
    ];

    /// The mode's name, as requests and the key's record (`vended_keys.mode`) write it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::WriteFiles => "write_files",
            Self::DeleteFiles => "delete_files",
            Self::FileCopy => "file_copy",
            Self::VersionCopy => "version_copy",
            Self::GitSides => "git_sides",
            Self::Commit => "commit",
            Self::Maintain => "maintain",
            Self::Keeper => "keeper",
            Self::PurgeOrg => "purge_org",
            Self::NetRestore => "net_restore",
            Self::PurgedCheck => "purged_check",
            Self::Stage => "stage",
            Self::ShareWrite => "share_write",
            Self::ShareRead => "share_read",
        }
    }

    /// Whether this is a client mode (`read`, `write`, `write_files`, `delete_files`), the modes a person's or
    /// compute's key is cut in.
    #[must_use]
    pub fn is_client(self) -> bool {
        matches!(
            self,
            Self::Read | Self::Write | Self::WriteFiles | Self::DeleteFiles
        )
    }

    /// Whether `caller` may ask for this mode (test 11). also gives `read` to the restore path and the Git
    /// module for one exact key, and `maintain` to the Git module for one copy's `conflicts/<operation id>/`
    /// folder; those bindings come with their shape checks in ST-T15g, so until then `read` is the client's
    /// and the ingestion path's (which [`check_caller`](super::check_caller) holds to one load attempt's folder)
    /// and `maintain` housekeeping's.
    #[must_use]
    pub fn allowed_from(self, caller: Caller) -> bool {
        match self {
            Self::Read => matches!(caller, Caller::Client | Caller::Ingest),
            Self::Write | Self::WriteFiles | Self::DeleteFiles => caller == Caller::Client,
            Self::FileCopy => caller == Caller::CopyWorker,
            Self::VersionCopy => caller == Caller::RestorePath,
            Self::GitSides => caller == Caller::GitModule,
            Self::Commit => caller == Caller::CommitPath,
            Self::Maintain => caller == Caller::Housekeeping,
            Self::Keeper | Self::PurgeOrg => caller == Caller::Housekeeping,
            Self::NetRestore => caller == Caller::StaffAction,
            Self::PurgedCheck => caller == Caller::MeterMapping,
            Self::Stage => caller == Caller::Ingest,
            Self::ShareWrite | Self::ShareRead => caller == Caller::ResultShare,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AccessMode, Caller};

    const CALLERS: [Caller; 10] = [
        Caller::Client,
        Caller::CommitPath,
        Caller::Housekeeping,
        Caller::StaffAction,
        Caller::MeterMapping,
        Caller::RestorePath,
        Caller::CopyWorker,
        Caller::GitModule,
        Caller::Ingest,
        Caller::ResultShare,
    ];

    #[test]
    fn internal_modes_never_reach_a_client() {
        for mode in AccessMode::ALL {
            let client_mode = matches!(
                mode,
                AccessMode::Read
                    | AccessMode::Write
                    | AccessMode::WriteFiles
                    | AccessMode::DeleteFiles
            );
            assert_eq!(mode.allowed_from(Caller::Client), client_mode, "{mode:?}");
        }
    }

    #[test]
    fn read_and_maintain_wait_for_their_shape_checks() {
        for caller in CALLERS {
            assert_eq!(
                AccessMode::Read.allowed_from(caller),
                matches!(caller, Caller::Client | Caller::Ingest),
                "{caller:?}"
            );
            assert_eq!(
                AccessMode::Maintain.allowed_from(caller),
                caller == Caller::Housekeeping,
                "{caller:?}"
            );
        }
    }

    #[test]
    fn purged_check_is_the_meter_mappings_only_mode() {
        for mode in AccessMode::ALL {
            assert_eq!(
                mode.allowed_from(Caller::MeterMapping),
                mode == AccessMode::PurgedCheck,
                "{mode:?}"
            );
        }
        for caller in CALLERS {
            assert_eq!(
                AccessMode::PurgedCheck.allowed_from(caller),
                caller == Caller::MeterMapping
            );
        }
    }

    #[test]
    fn each_cloud_internal_mode_has_one_path() {
        let bound = [
            (AccessMode::Commit, Caller::CommitPath),
            (AccessMode::Keeper, Caller::Housekeeping),
            (AccessMode::PurgeOrg, Caller::Housekeeping),
            (AccessMode::NetRestore, Caller::StaffAction),
            (AccessMode::VersionCopy, Caller::RestorePath),
            (AccessMode::FileCopy, Caller::CopyWorker),
            (AccessMode::GitSides, Caller::GitModule),
            (AccessMode::Stage, Caller::Ingest),
            (AccessMode::ShareWrite, Caller::ResultShare),
            (AccessMode::ShareRead, Caller::ResultShare),
        ];
        for (mode, only) in bound {
            for caller in CALLERS {
                assert_eq!(
                    mode.allowed_from(caller),
                    caller == only,
                    "{mode:?} from {caller:?}"
                );
            }
        }
    }
}
