// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd.toml`: the admin's settings that are not addresses, paths or secrets (those are variables). Read once,
//! at start. Its sections are `[admission]` and `[backup]`.

use krishiv_platform_computes::admission::Admission;
use serde::Deserialize;

use crate::backup::targets::BackupSettings;
use crate::serve::ServeError;

/// The file's path; optional (unset or empty: every setting has its default). A file that is named must read and hold
/// known keys in their ranges, or the start stops.
pub const SETTINGS_FILE: &str = "KRISHIV_PLATFORMD_CONFIG";

/// What the file holds. A section or key it does not know is refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The queue of compute starts.
    pub admission: Admission,
    /// Where backups may go.
    pub backup: BackupSettings,
}

impl Settings {
    /// The file [`SETTINGS_FILE`] names, or the defaults.
    ///
    /// # Errors
    /// [`ServeError::Config`] with the variable, the file and what is wrong in it.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ServeError> {
        let Some(path) = var(SETTINGS_FILE).filter(|path| !path.is_empty()) else {
            return Ok(Self::default());
        };
        let wrong = |what: String| ServeError::Config(format!("{SETTINGS_FILE}: {path}: {what}"));
        let text =
            std::fs::read_to_string(&path).map_err(|e| wrong(format!("cannot read: {e}")))?;
        let settings: Self = toml::from_str(&text).map_err(|e| wrong(e.to_string()))?;
        settings
            .admission
            .check()
            .map_err(|e| wrong(format!("[admission] {e}")))?;
        settings
            .backup
            .check()
            .map_err(|e| wrong(format!("[backup] {e}")))?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// What a file with `text` gives.
    fn read(text: &str) -> Result<Result<Settings, String>, std::io::Error> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("platformd.toml");
        std::fs::write(&path, text)?;
        let named = path.display().to_string();
        let got = Settings::from_vars(|name| (name == SETTINGS_FILE).then(|| named.clone()));
        Ok(got.map_err(|e| e.to_string()))
    }

    #[test]
    fn no_file_gives_the_defaults() -> TestResult {
        assert_eq!(Settings::from_vars(|_| None)?, Settings::default());
        assert_eq!(
            Settings::from_vars(|_| Some(String::new()))?,
            Settings::default()
        );
        assert_eq!(read("")?, Ok(Settings::default()));
        Ok(())
    }

    #[test]
    fn the_admission_section_is_read() -> TestResult {
        let got = read("[admission]\nqueue_max = 8\nqueue_max_per_workspace = 2\n")??;
        assert_eq!(got.admission.queue_max, 8);
        assert_eq!(got.admission.queue_max_per_workspace, 2);
        assert_eq!(got.admission.queue_max_wait_s, 300);
        Ok(())
    }

    #[test]
    fn a_file_that_is_wrong_stops_the_start_and_says_where() -> TestResult {
        for (text, part) in [
            ("[admissions]\nqueue_max = 8", "admissions"),
            ("[admission]\nretry_cap = 3", "retry_cap"),
            ("[admission]\nqueue_max = 0", "[admission] queue_max is 0"),
            ("[admission", "TOML parse error"),
            ("[backup]\nkeep = 3", "keep"),
            (
                "[backup.targets.install]\nurl = \"https://s3.example.com\"\nbucket = \"copies\"\n\
                 credentials_file = \"/k\"\nsame_machine = false",
                "[backup] target `install`",
            ),
        ] {
            let refused = read(text)?.err().unwrap_or_default();
            assert!(refused.contains(SETTINGS_FILE), "{refused}");
            assert!(refused.contains(part), "{refused}");
        }
        let missing = Settings::from_vars(|_| Some("/nonexistent/platformd.toml".to_owned()));
        assert!(missing.is_err_and(|e| e.to_string().contains("cannot read")));
        Ok(())
    }
}
