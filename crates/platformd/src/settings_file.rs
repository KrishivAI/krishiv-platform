// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd.toml`: the admin's settings that are not addresses, paths or secrets (those are variables). Read once,
//! at start. Its sections are `[admission]`, `[backup]`, `[jobs]`, `[limits]` and `[mail]`.

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::{Admission, OutOfRange};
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
    /// The jobs' runs.
    pub jobs: JobSettings,
    /// How fast one principal and one organization may call the API; off unless it is turned on.
    pub limits: RequestLimits,
    /// The emails of the organizations.
    pub mail: MailSettings,
}

/// `[mail]`: the emails of the organizations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailSettings {
    /// The most emails one organization sends in a day (UTC); 0 sends none.
    pub daily_limit: u32,
}

impl Default for MailSettings {
    fn default() -> Self {
        Self {
            daily_limit: krishiv_platform_identity::org_mail::DAILY_LIMIT,
        }
    }
}

impl MailSettings {
    /// Checks every value's range.
    ///
    /// # Errors
    /// The first value out of its range.
    pub fn check(&self) -> Result<(), OutOfRange> {
        let max = 100_000;
        if self.daily_limit <= max {
            return Ok(());
        }
        Err(OutOfRange {
            key: "daily_limit",
            value: self.daily_limit,
            min: 0,
            max,
        })
    }
}

/// `[jobs]`: what is kept of the jobs' runs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobSettings {
    /// The days a run's logs are kept after it ended.
    pub log_retention_days: u32,
    /// The images a `container` task may run, each `name@sha256:digest`; empty runs none.
    pub container_images: Vec<String>,
}

impl Default for JobSettings {
    fn default() -> Self {
        Self {
            log_retention_days: 30,
            container_images: Vec::new(),
        }
    }
}

impl JobSettings {
    /// Checks every value's range.
    ///
    /// # Errors
    /// The first value out of its range.
    pub fn check(&self) -> Result<(), OutOfRange> {
        let (min, max) = (1, 3650);
        if (min..=max).contains(&self.log_retention_days) {
            return Ok(());
        }
        Err(OutOfRange {
            key: "log_retention_days",
            value: self.log_retention_days,
            min,
            max,
        })
    }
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
        settings
            .limits
            .check()
            .map_err(|e| wrong(format!("[limits] {e}")))?;
        settings
            .jobs
            .check()
            .map_err(|e| wrong(format!("[jobs] {e}")))?;
        settings
            .mail
            .check()
            .map_err(|e| wrong(format!("[mail] {e}")))?;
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
    fn the_limits_section_is_read_and_is_off_by_default() -> TestResult {
        assert!(!read("[limits]\nprincipal_burst = 90\n")??.limits.enabled);
        let got = read("[limits]\nenabled = true\nprincipal_per_minute = 1200\n")??.limits;
        assert!(got.enabled);
        assert_eq!(got.principal_per_minute, 1200);
        assert_eq!(got.principal_burst, 60);
        assert_eq!(got.organization_per_minute, 3000);
        Ok(())
    }

    #[test]
    fn the_jobs_section_is_read() -> TestResult {
        assert_eq!(read("[jobs]\n")??.jobs.log_retention_days, 30);
        let got = read("[jobs]\nlog_retention_days = 7\n")??;
        assert_eq!(got.jobs.log_retention_days, 7);
        assert_eq!(got.admission, Admission::default());
        Ok(())
    }

    #[test]
    fn the_mail_section_is_read() -> TestResult {
        assert_eq!(read("[mail]\n")??.mail.daily_limit, 50);
        assert_eq!(read("[mail]\ndaily_limit = 0\n")??.mail.daily_limit, 0);
        Ok(())
    }

    #[test]
    fn a_file_that_is_wrong_stops_the_start_and_says_where() -> TestResult {
        for (text, part) in [
            ("[admissions]\nqueue_max = 8", "admissions"),
            ("[admission]\nretry_cap = 3", "retry_cap"),
            ("[admission]\nqueue_max = 0", "[admission] queue_max is 0"),
            (
                "[limits]\nprincipal_burst = 4",
                "[limits] principal_burst is 4",
            ),
            ("[limits]\nburst = 4", "burst"),
            (
                "[jobs]\nlog_retention_days = 0",
                "[jobs] log_retention_days is 0",
            ),
            (
                "[jobs]\nlog_retention_days = 3651",
                "[jobs] log_retention_days is 3651",
            ),
            (
                "[mail]\ndaily_limit = 100001",
                "[mail] daily_limit is 100001",
            ),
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
