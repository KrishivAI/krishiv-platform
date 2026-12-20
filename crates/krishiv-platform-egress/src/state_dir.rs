// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program's way to the wanted state: platformd puts the file [`WANTED`] in a directory, and the program answers
//! with [`APPLIED`] beside it. So the program has no port for orders that a sandbox could find.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use krishiv_platform_types::log::Cause;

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

/// How long the ports stay open without a whole [`WANTED`].
const GRACE: Duration = Duration::from_secs(2);

/// How old [`WANTED`] may be before the log says so. platformd writes it every minute, changed or not.
const UNCONFIRMED: Duration = Duration::from_secs(5 * 60);

/// Why a [`WANTED`] does not count.
#[derive(Debug, thiserror::Error)]
enum StateError {
    #[error("not read: {0}")]
    Read(#[source] io::Error),
    #[error("not understood: {0}")]
    Parse(#[source] serde_json::Error),
    #[error("written for another run of the program")]
    OtherRun,
    #[error("version {0} after version {1}")]
    Old(u64, u64),
}

impl StateError {
    /// What the log says of it.
    fn cause(&self) -> Cause {
        match self {
            Self::Read(error) => Cause::new("not read: ").io_kind(error.kind()),
            Self::Parse(error) => Cause::new("not understood, at line ").number(error.line()),
            Self::OtherRun => Cause::new("written for another run of the program"),
            Self::Old(..) => Cause::new("older than the state before"),
        }
    }

    /// How long the state before stays.
    fn grace(&self) -> Duration {
        match self {
            Self::Read(_) => GRACE,
            Self::Parse(error) if error.is_eof() => GRACE,
            Self::Parse(_) | Self::OtherRun | Self::Old(..) => Duration::ZERO,
        }
    }
}

/// The state in `text`, when it is for the run of `answer` and newer than the version there, or the `last` one again.
fn understand(
    text: Vec<u8>,
    last: &[u8],
    answer: &Applied,
) -> Result<(Vec<u8>, Wanted), StateError> {
    let wanted: Wanted = serde_json::from_slice(&text).map_err(StateError::Parse)?;
    if wanted.run != answer.run {
        return Err(StateError::OtherRun);
    }
    if text != last && wanted.version <= answer.version {
        return Err(StateError::Old(wanted.version, answer.version));
    }
    Ok((text, wanted))
}

/// Finds out that nobody confirms the rules any more.
#[derive(Debug, Default)]
struct Unconfirmed {
    said: bool,
}

impl Unconfirmed {
    /// Whether to say it now: once for every time that the file grew too old.
    fn look(&mut self, written: SystemTime, now: SystemTime) -> bool {
        // A file from the future is a clock that was set back: not old.
        let old = now
            .duration_since(written)
            .is_ok_and(|age| age >= UNCONFIRMED);
        let say = old && !self.said;
        self.said = old;
        say
    }
}

/// A word for one run of the program, that no earlier run had.
///
/// # Errors
/// The system has no randomness.
pub fn new_run() -> Result<String, getrandom::Error> {
    let mut word = [0; 16];
    getrandom::fill(&mut word)?;
    Ok(format!("{:032x}", u128::from_ne_bytes(word)))
}

/// The directory of the two files.
#[derive(Debug, Clone)]
pub struct StateDir(PathBuf);

impl StateDir {
    /// The directory at `path`.
    #[must_use]
    pub const fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// Keeps `proxy` as the file says, for ever. `run` is this run's word, from [`new_run`]: a state written for
    /// another run opens nothing.
    ///
    /// Without a current state everything is closed. A file that is missing, cannot be read or ends too early may be
    /// one that is being replaced, so it has two seconds to become whole; one that is whole and wrong has none.
    ///
    /// The age of a file closes nothing: sandboxes keep their connections while platformd restarts. When platformd has
    /// not written the file for five minutes and a sandbox is open, the log says so once.
    ///
    /// The two files are read and written on the thread that polls this future, not on the runtime's blocking threads:
    /// the lookups of sandboxes run there, and a change of the rules must not wait for them. Give it a thread that
    /// serves nothing else, as `block_on` does in the program.
    pub async fn follow(&self, proxy: &mut Proxy, run: &str) {
        let mut answer = Applied {
            run: run.to_owned(),
            ..Applied::default()
        };
        let mut answered = false;
        // The text the open ports come from, and whether they are open.
        let mut last = Vec::new();
        let mut current = false;
        let mut bad_since = None;
        let mut unconfirmed = Unconfirmed::default();
        loop {
            let (read, written) = match self.read() {
                Ok((text, written)) => (Ok(text), Some(written)),
                Err(error) => (Err(error), None),
            };
            match read {
                Ok(text) if text == last && current && answer.failed.is_empty() => bad_since = None,
                read => match read
                    .map_err(StateError::Read)
                    .and_then(|text| understand(text, &last, &answer))
                {
                    Ok((text, wanted)) => {
                        // Again and again while one failed: a network may be attached a moment after the file names it.
                        let applied = proxy.apply(&wanted).await;
                        answered &= applied == answer;
                        answer = applied;
                        last = text;
                        current = true;
                        bad_since = None;
                    }
                    Err(error) => {
                        let since = *bad_since.get_or_insert_with(|| {
                            tracing::warn!(cause = %error.cause(), "no current wanted.json");
                            Instant::now()
                        });
                        if current && since.elapsed() >= error.grace() {
                            proxy.close().await;
                            tracing::warn!(cause = %error.cause(), "everything closed");
                            answer.open.clear();
                            answer.failed.clear();
                            current = false;
                            answered = false;
                        }
                    }
                },
            }
            if let Some(written) = written
                && !answer.open.is_empty()
                && unconfirmed.look(written, SystemTime::now())
            {
                tracing::warn!(
                    cause = %Cause::new("sandboxes open: ").number(answer.open.len()),
                    "nobody has confirmed the rules for five minutes: is platformd running? The open ports stay open"
                );
            }
            if !answered {
                let written = self.write(&answer);
                if let Err(error) = &written {
                    tracing::warn!(cause = %Cause::default().io_kind(error.kind()), "applied.json not written");
                }
                answered = written.is_ok();
            }
            tokio::time::sleep(EVERY).await;
        }
    }

    /// The text of the file, and when it was written.
    fn read(&self) -> io::Result<(Vec<u8>, SystemTime)> {
        let mut text = Vec::new();
        let file = File::open(self.0.join(WANTED))?;
        let written = file.metadata()?.modified()?;
        file.take(LARGEST).read_to_end(&mut text)?;
        Ok((text, written))
    }

    fn write(&self, applied: &Applied) -> io::Result<()> {
        let new = self.0.join("applied.json.new");
        fs::write(&new, serde_json::to_vec(applied)?)?;
        fs::rename(&new, self.0.join(APPLIED))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_that_nobody_confirms_are_said_once() {
        let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let after = |seconds| written + Duration::from_secs(seconds);
        let mut unconfirmed = Unconfirmed::default();
        assert!(!unconfirmed.look(written, after(0)));
        assert!(!unconfirmed.look(written, after(299)));
        assert!(unconfirmed.look(written, after(300)));
        assert!(!unconfirmed.look(written, after(301)));
        // Confirmed again, and left alone again.
        assert!(!unconfirmed.look(after(310), after(311)));
        assert!(unconfirmed.look(after(310), after(610)));
        // Written "later" than now.
        assert!(!unconfirmed.look(after(900), after(800)));
    }
}
