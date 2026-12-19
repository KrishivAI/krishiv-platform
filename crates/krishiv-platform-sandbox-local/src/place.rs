// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a sandbox's files are.

use std::path::{Path, PathBuf};

use uuid::Uuid;

/// The directory of one sandbox, `<root>/<id>`, and what is in it.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    dir: PathBuf,
}

impl Place {
    /// The place of sandbox `id` under `root`.
    pub(crate) fn new(root: &Path, id: Uuid) -> Self {
        Self {
            dir: root.join(id.to_string()),
        }
    }

    /// The directory itself. The user code may read and write only what the methods below say.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// The agent's configuration, with the first credential in it; the agent removes it when it has read it.
    pub(crate) fn agent_config(&self) -> PathBuf {
        self.dir.join("agent.json")
    }

    /// The agent's socket.
    pub(crate) fn socket(&self) -> PathBuf {
        self.dir.join("sandboxd.sock")
    }

    /// The user code's home; it may write there.
    pub(crate) fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    /// The identity files; the user code reads them.
    pub(crate) fn identity(&self) -> PathBuf {
        self.dir.join("identity")
    }

    /// Temporary files; the user code may write there.
    pub(crate) fn tmp(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    /// Where a task leaves its values; it may write there.
    pub(crate) fn values(&self) -> PathBuf {
        self.dir.join("values")
    }

    /// The parent of the log rings.
    pub(crate) fn logs(&self) -> PathBuf {
        self.dir.join("logs")
    }

    /// The log ring of the sandbox's one run.
    pub(crate) fn ring(&self) -> PathBuf {
        self.logs().join("1")
    }

    /// What the log writer itself has to say.
    pub(crate) fn writer_errors(&self) -> PathBuf {
        self.dir.join("logwriter.err")
    }
}
