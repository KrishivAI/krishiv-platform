// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program's way to the wanted state: platformd puts the file [`WANTED`] in a directory, and the program answers
//! with [`APPLIED`] beside it. So the program has no port for orders that a sandbox could find.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use tokio::io::AsyncReadExt as _;

use crate::proxy::Proxy;
use crate::wanted::{Applied, Wanted};

/// The file platformd writes, a [`Wanted`] in JSON.
pub const WANTED: &str = "wanted.json";
/// The file the program writes, an [`Applied`] in JSON.
pub const APPLIED: &str = "applied.json";

/// How often [`WANTED`] is read.
const EVERY: Duration = Duration::from_millis(200);
/// The most bytes of [`WANTED`].
const LARGEST: u64 = 16 * 1024 * 1024;

/// The directory of the two files.
#[derive(Debug, Clone)]
pub struct StateDir(PathBuf);

impl StateDir {
    /// The directory at `path`.
    #[must_use]
    pub const fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// Keeps `proxy` as the file says, for ever. A file that is missing, half written or not understood changes
    /// nothing: the state before it stays, and [`APPLIED`] goes on naming that state's version.
    pub async fn follow(&self, proxy: &mut Proxy) {
        let mut last = Vec::new();
        let mut retry = false;
        let mut complained = false;
        loop {
            match self.read().await {
                Ok(text) if text == last && !retry => {}
                Ok(text) => match serde_json::from_slice::<Wanted>(&text) {
                    Ok(wanted) => {
                        let applied = proxy.apply(&wanted).await;
                        let written = self.write(&applied).await;
                        if let Err(error) = &written {
                            tracing::warn!(%error, "{APPLIED} not written");
                        }
                        // A network may be attached a moment after the file names it.
                        retry = written.is_err() || !applied.failed.is_empty();
                        complained = false;
                        last = text;
                    }
                    Err(error) if !complained => {
                        tracing::warn!(%error, "{WANTED} not understood");
                        complained = true;
                    }
                    Err(_) => {}
                },
                Err(error) if error.kind() != io::ErrorKind::NotFound && !complained => {
                    tracing::warn!(%error, "{WANTED} not read");
                    complained = true;
                }
                Err(_) => {}
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    async fn read(&self) -> io::Result<Vec<u8>> {
        let file = tokio::fs::File::open(self.0.join(WANTED)).await?;
        let mut text = Vec::new();
        file.take(LARGEST).read_to_end(&mut text).await?;
        Ok(text)
    }

    async fn write(&self, applied: &Applied) -> io::Result<()> {
        let new = self.0.join("applied.json.new");
        tokio::fs::write(&new, serde_json::to_vec(applied)?).await?;
        tokio::fs::rename(&new, self.0.join(APPLIED)).await
    }
}
