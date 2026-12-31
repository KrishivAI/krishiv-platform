// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `platformd.toml`: the admin's settings that are not addresses, paths or secrets (those are variables). Read once,
//! at start. Its sections are `[admission]`, `[backup]`, `[compute]`,
//! `[jobs]`, `[limits]` and `[mail]`.

use std::collections::BTreeMap;
use std::fmt;

use krishiv_platform_api::limits::RequestLimits;
use krishiv_platform_computes::admission::{Admission, OutOfRange};
use krishiv_platform_computes::sizes::{SizeError, SizeList};
use krishiv_platform_types::Currency;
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
    /// What an hour of each compute size costs.
    pub compute: ComputeSettings,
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

/// The most an hour of a size may cost, in the currency's smallest unit.
const COST_PER_HOUR_MAX: u64 = 1_000_000_000;

/// `[compute]`: the admin's own rates, which every cost the platform shows is worked out from. Without them no cost
/// is shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ComputeSettings {
    /// The currency of the rates: three capital letters, such as `EUR`.
    pub currency: Option<String>,
    /// The cost of an hour by size name, in the currency's smallest unit (120 is EUR 1.20); 0 is free.
    pub cost_per_hour: BTreeMap<String, u64>,
}

impl ComputeSettings {
    /// The install's size list with these rates on it.
    ///
    /// # Errors
    /// The first key that is wrong.
    pub fn size_list(&self) -> Result<SizeList, ComputeSettingsError> {
        let currency = self
            .currency
            .as_ref()
            .map(|code| {
                code.parse::<Currency>()
                    .map_err(|_| ComputeSettingsError::Currency(code.clone()))
            })
            .transpose()?;
        if currency.is_none() && !self.cost_per_hour.is_empty() {
            return Err(ComputeSettingsError::NoCurrency);
        }
        if let Some((name, rate)) = self
            .cost_per_hour
            .iter()
            .find(|(_, rate)| **rate > COST_PER_HOUR_MAX)
        {
            return Err(ComputeSettingsError::TooDear(name.clone(), *rate));
        }
        let sizes = SizeList::open_default()
            .with_rates(&self.cost_per_hour)
            .map_err(ComputeSettingsError::Size)?;
        Ok(match currency {
            Some(currency) => sizes.priced_in(currency),
            None => sizes,
        })
    }
}

/// What is wrong in `[compute]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputeSettingsError {
    /// `currency` is not three capital letters.
    Currency(String),
    /// There are rates and no `currency`.
    NoCurrency,
    /// A size's rate is above the most allowed.
    TooDear(String, u64),
    /// A rate is for a size the list does not have.
    Size(SizeError),
}

impl fmt::Display for ComputeSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Currency(code) => {
                write!(f, "currency is {code:?}: it takes three capital letters")
            }
            Self::NoCurrency => f.write_str("currency is not set, and cost_per_hour has rates"),
            Self::TooDear(name, rate) => write!(
                f,
                "cost_per_hour.{name} is {rate}: it takes 0 to {COST_PER_HOUR_MAX}"
            ),
            Self::Size(e) => write!(f, "cost_per_hour: {e}"),
        }
    }
}

impl std::error::Error for ComputeSettingsError {}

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
            .compute
            .size_list()
            .map_err(|e| wrong(format!("[compute] {e}")))?;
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
    fn the_compute_section_puts_the_rates_on_the_sizes() -> TestResult {
        let got =
            read("[compute]\ncurrency = \"EUR\"\n[compute.cost_per_hour]\nM = 120\nXS = 0\n")??;
        assert_eq!(got.compute.currency.as_deref(), Some("EUR"));
        let list = got.compute.size_list()?;
        assert_eq!(list.get("M")?.cost_per_hour, Some(120));
        assert_eq!(list.get("XS")?.cost_per_hour, Some(0));
        assert_eq!(list.get("S")?.cost_per_hour, None);
        assert!(read("[compute]\ncurrency = \"JPY\"\n")?.is_ok());
        assert_eq!(
            ComputeSettings::default().size_list()?,
            SizeList::open_default()
        );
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
            (
                "[compute.cost_per_hour]\nM = 1",
                "[compute] currency is not set",
            ),
            (
                "[compute]\ncurrency = \"eur\"",
                "[compute] currency is \"eur\"",
            ),
            (
                "[compute]\ncurrency = \"EURO\"",
                "[compute] currency is \"EURO\"",
            ),
            (
                "[compute]\ncurrency = \"EUR\"\ncost_per_hour = { XXL = 1 }",
                "[compute] cost_per_hour: no compute size \"XXL\"",
            ),
            (
                "[compute]\ncurrency = \"EUR\"\ncost_per_hour = { M = 1000000001 }",
                "[compute] cost_per_hour.M is 1000000001",
            ),
            (
                "[compute]\ncurrency = \"EUR\"\ncost_per_hour = { M = -1 }",
                "cost_per_hour",
            ),
            ("[compute]\nsizes = []", "sizes"),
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
