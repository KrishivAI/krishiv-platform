// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The operator's own configuration: a TOML file with one `[operator]` table, written by the `krishiv` chart's
//! ConfigMap (`charts/krishiv/templates/operator.yaml`). Unknown keys are refused, so a misspelt key is an error
//! at start, never a default taken in silence.
//!
//! ```toml
//! [operator]
//! install_id = "inst-1"                         # the krishiv.ai/install label value it watches (F11)
//! image_prefixes = ["ghcr.io/krishiv-ai/"]      # registry prefixes a spec.image must start with (F11)
//! fetch_image = "ghcr.io/krishiv-ai/fetch:1"    # its environment-fetch init container (F8, D4)
//! collector_image = "ghcr.io/krishiv-ai/collector:1"  # the member Pod's collector sidecar (§6.8)
//! ```

use std::path::Path;

use serde::Deserialize;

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
    image_prefixes: Vec<String>,
    fetch_image: String,
    collector_image: String,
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
    image_prefixes: Vec<String>,
    fetch_image: String,
    collector_image: String,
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
    /// Not TOML, an unknown or missing key, an empty `install_id`, no prefix, a prefix that does not end at a
    /// path boundary (`/`), or a `fetch_image` or `collector_image` off the list.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let File { operator: t } = toml::from_str(text)?;
        if t.install_id.trim().is_empty() {
            return Err(ConfigError::Invalid("install_id is empty".to_owned()));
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
            image_prefixes: t.image_prefixes,
            fetch_image: t.fetch_image,
            collector_image: t.collector_image,
        };
        for (key, image) in [
            ("fetch_image", &config.fetch_image),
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

    /// The image of the environment-fetch init container.
    #[must_use]
    pub fn fetch_image(&self) -> &str {
        &self.fetch_image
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
image_prefixes = ["ghcr.io/krishiv-ai/", "registry.example/"]
fetch_image = "ghcr.io/krishiv-ai/fetch:1"
collector_image = "ghcr.io/krishiv-ai/collector:1"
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
        assert_eq!(c.fetch_image(), "ghcr.io/krishiv-ai/fetch:1");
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
            refused(&GOOD.replace("ghcr.io/krishiv-ai/fetch:1", "docker.io/fetch:1"))
                .contains("fetch_image \"docker.io/fetch:1\" is not under image_prefixes")
        );
        assert!(
            refused(&GOOD.replace("ghcr.io/krishiv-ai/collector:1", "docker.io/c:1"))
                .contains("collector_image \"docker.io/c:1\" is not under image_prefixes")
        );
        assert!(refused(&format!("{GOOD}extra = 1\n")).contains("not an operator configuration"));
        assert!(
            refused("[operator]\ninstall_id = \"a\"\n").contains("not an operator configuration")
        );
    }
}
