// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The operator's own configuration: a TOML file with one `[operator]` table, written by the `krishiv` chart's
//! ConfigMap (`charts/krishiv/templates/operator.yaml`). Unknown keys are refused, so a misspelt key is an error
//! at start, never a default taken in silence.
//!
//! ```toml
//! [operator]
//! install_id = "inst-1"                         # the krishiv.ai/install label value it watches (F11)
//! namespace = "krishiv-computes"                # the one namespace of member objects and Pods (d755a152 F9)
//! image_prefixes = ["ghcr.io/krishiv-ai/"]      # registry prefixes a spec.image must start with (F11)
//! operator_image = "ghcr.io/krishiv-ai/krishiv-operator:0.2.0"  # its own image: runs `fetch` (D4, P2 2)
//! collector_image = "ghcr.io/krishiv-ai/collector:1"  # the member Pod's collector sidecar (§6.8)
//! engine_min_version = "0.4.0"                  # the first engine whose `server` takes every setting (P2 3)
//! fetch_max_entries = 500000                    # optional: the fetch's entry count (P2 2; default 500,000)
//! ```

use std::fmt;
use std::path::Path;

use serde::Deserialize;

/// The fetch's default entry count (delta 03272f025 P2 2): directories and links count too.
pub const DEFAULT_FETCH_MAX_ENTRIES: u64 = 500_000;

/// Why the configuration is not taken.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("{path}: {source}")]
    Read {
        /// The file.
        path: String,
        /// The read error.
        source: std::io::Error,
    },
    /// Not TOML, an unknown or a missing key.
    #[error("not an operator configuration: {0}")]
    Parse(#[from] toml::de::Error),
    /// A value outside its rule.
    #[error("{0}")]
    Invalid(String),
}

/// The checked configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorConfig {
    install_id: String,
    namespace: String,
    image_prefixes: Vec<String>,
    operator_image: String,
    collector_image: String,
    engine_min_version: EngineVersion,
    fetch_max_entries: u64,
}

/// An engine release version `MAJOR.MINOR.PATCH`, with an optional pre-release (`-rc1`), which orders before the
/// release of the same three numbers. Pre-releases of one release compare their runs of digits as numbers and
/// the rest as text, so `-rc10` is after `-rc2` (review 92643b700 nit 6).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EngineVersion {
    numbers: (u64, u64, u64),
    /// `true` for a release: it orders after every pre-release of its numbers.
    release: bool,
    /// The pre-release cut into runs of digits and of other characters.
    pre_key: Vec<PrePart>,
    pre: String,
}

/// A run of a pre-release: a number orders before text, as in semantic versioning.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PrePart {
    Number(u64),
    Text(String),
}

fn pre_key(pre: &str) -> Vec<PrePart> {
    let mut parts = Vec::new();
    let mut run = String::new();
    for c in pre.chars() {
        if !run.is_empty() && run.starts_with(|r: char| r.is_ascii_digit()) != c.is_ascii_digit() {
            parts.push(pre_part(&run));
            run.clear();
        }
        run.push(c);
    }
    if !run.is_empty() {
        parts.push(pre_part(&run));
    }
    parts
}

fn pre_part(run: &str) -> PrePart {
    run.parse::<u64>()
        .map_or_else(|_| PrePart::Text(run.to_owned()), PrePart::Number)
}

impl EngineVersion {
    /// Parses `MAJOR.MINOR.PATCH[-PRE]`, with numbers of digits only and `PRE` of ASCII letters, digits and `.`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|p| {
            (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse::<u64>().ok())
                .flatten()
        });
        let numbers = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some() {
            return None;
        }
        if let Some(p) = pre
            && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
        {
            return None;
        }
        Some(Self {
            numbers,
            release: pre.is_none(),
            pre_key: pre_key(pre.unwrap_or_default()),
            pre: pre.unwrap_or_default().to_owned(),
        })
    }
}

impl fmt::Display for EngineVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (a, b, c) = self.numbers;
        write!(f, "{a}.{b}.{c}")?;
        if !self.release {
            write!(f, "-{}", self.pre)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    operator: Table,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    install_id: String,
    namespace: String,
    image_prefixes: Vec<String>,
    operator_image: String,
    collector_image: String,
    engine_min_version: String,
    fetch_max_entries: Option<u64>,
}

impl OperatorConfig {
    /// Reads and checks the file at `path`.
    ///
    /// # Errors
    /// The file cannot be read, or [`OperatorConfig::parse`] refuses it.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        Self::parse(&text)
    }

    /// Parses and checks the file's text.
    ///
    /// # Errors
    /// Not TOML, an unknown or missing key, an empty `install_id` or `namespace`, no prefix, a prefix that does
    /// not end at a path boundary (`/`), an `operator_image` or `collector_image` off the list, an
    /// `engine_min_version` that is not a version, or a `fetch_max_entries` of `0`.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let File { operator: t } = toml::from_str(text)?;
        if t.install_id.trim().is_empty() {
            return Err(ConfigError::Invalid("install_id is empty".to_owned()));
        }
        if t.namespace.trim().is_empty() {
            return Err(ConfigError::Invalid("namespace is empty".to_owned()));
        }
        let engine_min_version = EngineVersion::parse(&t.engine_min_version).ok_or_else(|| {
            ConfigError::Invalid(format!(
                "engine_min_version {:?} is not MAJOR.MINOR.PATCH",
                t.engine_min_version
            ))
        })?;
        let fetch_max_entries = t.fetch_max_entries.unwrap_or(DEFAULT_FETCH_MAX_ENTRIES);
        if fetch_max_entries == 0 {
            return Err(ConfigError::Invalid(
                "fetch_max_entries is 0: no environment could be fetched".to_owned(),
            ));
        }
        if t.image_prefixes.is_empty() {
            return Err(ConfigError::Invalid(
                "image_prefixes is empty: no image would be allowed".to_owned(),
            ));
        }
        // A prefix that stops inside a path segment would let `ghcr.io/krishiv-ai` allow `ghcr.io/krishiv-ai-x/`.
        if let Some(p) = t
            .image_prefixes
            .iter()
            .find(|p| !p.ends_with('/') || p.len() < 2)
        {
            return Err(ConfigError::Invalid(format!(
                "image prefix {p:?} must end with '/' (a registry or repository path)"
            )));
        }
        let config = Self {
            install_id: t.install_id,
            namespace: t.namespace,
            image_prefixes: t.image_prefixes,
            operator_image: t.operator_image,
            collector_image: t.collector_image,
            engine_min_version,
            fetch_max_entries,
        };
        for (key, image) in [
            ("operator_image", &config.operator_image),
            ("collector_image", &config.collector_image),
        ] {
            if !config.image_allowed(image) {
                return Err(ConfigError::Invalid(format!(
                    "{key} {image:?} is not under image_prefixes"
                )));
            }
        }
        Ok(config)
    }

    /// The install id whose objects this operator reconciles.
    #[must_use]
    pub fn install_id(&self) -> &str {
        &self.install_id
    }

    /// The namespace whose objects it watches and where it makes Pods and Services.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// The operator's own image: the environment-fetch init container runs it as `krishiv-operator fetch`.
    #[must_use]
    pub fn operator_image(&self) -> &str {
        &self.operator_image
    }

    /// The first engine version whose `server` takes every setting `platformd` writes.
    #[must_use]
    pub fn engine_min_version(&self) -> &EngineVersion {
        &self.engine_min_version
    }

    /// The most entries (files, directories, links) the fetch unpacks.
    #[must_use]
    pub fn fetch_max_entries(&self) -> u64 {
        self.fetch_max_entries
    }

    /// The image of the member Pod's collector sidecar.
    #[must_use]
    pub fn collector_image(&self) -> &str {
        &self.collector_image
    }

    /// Whether `image` starts with one of the configured prefixes and names something after it.
    #[must_use]
    pub fn image_allowed(&self, image: &str) -> bool {
        self.image_prefixes
            .iter()
            .any(|p| image.len() > p.len() && image.starts_with(p.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
[operator]
install_id = "inst-1"
namespace = "krishiv-computes"
image_prefixes = ["ghcr.io/krishiv-ai/", "registry.example/"]
operator_image = "ghcr.io/krishiv-ai/operator:1"
collector_image = "ghcr.io/krishiv-ai/collector:1"
engine_min_version = "0.4.0"
"#;

    fn refused(text: &str) -> String {
        match OperatorConfig::parse(text) {
            Ok(c) => format!("taken: {c:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn a_good_file_is_taken() -> Result<(), ConfigError> {
        let c = OperatorConfig::parse(GOOD)?;
        assert_eq!(c.install_id(), "inst-1");
        assert_eq!(c.namespace(), "krishiv-computes");
        assert_eq!(c.operator_image(), "ghcr.io/krishiv-ai/operator:1");
        assert_eq!(c.engine_min_version().to_string(), "0.4.0");
        assert_eq!(c.fetch_max_entries(), DEFAULT_FETCH_MAX_ENTRIES);
        let c = OperatorConfig::parse(&format!("{GOOD}fetch_max_entries = 10\n"))?;
        assert_eq!(c.fetch_max_entries(), 10);
        Ok(())
    }

    #[test]
    fn images_are_allowed_only_under_a_whole_prefix() -> Result<(), ConfigError> {
        let c = OperatorConfig::parse(GOOD)?;
        assert!(c.image_allowed("ghcr.io/krishiv-ai/engine:0.2"));
        assert!(c.image_allowed("registry.example/a/b@sha256:00"));
        assert!(!c.image_allowed("ghcr.io/krishiv-ai-x/engine:0.2"));
        assert!(!c.image_allowed("ghcr.io/krishiv-ai/"));
        assert!(!c.image_allowed("docker.io/library/busybox"));
        Ok(())
    }

    #[test]
    fn bad_files_are_refused() {
        assert!(refused(&GOOD.replace("inst-1", " ")).contains("install_id is empty"));
        assert!(
            refused(&GOOD.replace(r#""ghcr.io/krishiv-ai/", "registry.example/""#, ""))
                .contains("image_prefixes is empty")
        );
        assert!(
            refused(&GOOD.replace("registry.example/", "registry.example"))
                .contains("must end with '/'")
        );
        assert!(
            refused(&GOOD.replace("ghcr.io/krishiv-ai/operator:1", "docker.io/op:1"))
                .contains("operator_image \"docker.io/op:1\" is not under image_prefixes")
        );
        assert!(
            refused(&GOOD.replace("ghcr.io/krishiv-ai/collector:1", "docker.io/c:1"))
                .contains("collector_image \"docker.io/c:1\" is not under image_prefixes")
        );
        assert!(refused(&format!("{GOOD}extra = 1\n")).contains("not an operator configuration"));
        assert!(refused(&GOOD.replace("krishiv-computes", "")).contains("namespace is empty"));
        for bad in ["0.4", "0.4.0.1", "v0.4.0", "0.4.x", "0.4.0-", "latest"] {
            assert!(
                refused(&GOOD.replace("\"0.4.0\"", &format!("{bad:?}")))
                    .contains("is not MAJOR.MINOR.PATCH"),
                "{bad}"
            );
        }
        assert!(
            refused(&format!("{GOOD}fetch_max_entries = 0\n")).contains("fetch_max_entries is 0")
        );
        assert!(
            refused("[operator]\ninstall_id = \"a\"\n").contains("not an operator configuration")
        );
    }

    #[test]
    fn versions_order_with_pre_releases_before_their_release() {
        let v = |t: &str| EngineVersion::parse(t);
        assert!(v("0.4.0") > v("0.3.9"));
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("0.4.0") > v("0.4.0-rc2"));
        assert!(v("0.4.0-rc2") > v("0.4.0-rc1"));
        assert!(v("0.4.0-rc10") > v("0.4.0-rc2"));
        assert!(v("0.4.0-rc.10") > v("0.4.0-rc.9"));
        assert!(v("0.4.0-beta1") > v("0.4.0-alpha2"));
        assert!(v("0.4.0-rc1") > v("0.3.1"));
        assert_eq!(
            v("1.2.3-rc.1").map(|v| v.to_string()).as_deref(),
            Some("1.2.3-rc.1")
        );
        assert_eq!(v("1.2"), None);
        assert_eq!(v("1.2.3-a/b"), None);
    }
}
