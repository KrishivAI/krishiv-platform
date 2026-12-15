// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `licensing.toml`: the header check and the boundary guard.

use std::path::Path;

use serde::Deserialize;

use crate::files;

/// The parsed `licensing.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Licensing {
    identifier: String,
    copyright: String,
    extensions: Vec<String>,
    yaml_under: Vec<String>,
    #[expect(
        dead_code,
        reason = "read by the npm licence check, which lands with the UI's lock file"
    )]
    allowed: Vec<String>,
    #[serde(default)]
    island_crate: Vec<Island>,
    #[serde(default)]
    island_file: Vec<Island>,
    #[serde(default)]
    copied: Vec<Copied>,
    #[serde(default)]
    exempt: Vec<Exempt>,
    #[serde(default)]
    former_holder: Vec<FormerHolder>,
    closed_guard: ClosedGuard,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Island {
    path: String,
    licence: String,
    #[expect(dead_code, reason = "documentation for the reader of licensing.toml")]
    reason: String,
}

/// A file copied from another repository (NOTICE): where from, and the identifier it keeps.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Copied {
    path: String,
    #[expect(dead_code, reason = "documentation for the reader of licensing.toml")]
    origin: String,
    identifier: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exempt {
    path: String,
    #[expect(dead_code, reason = "documentation for the reader of licensing.toml")]
    reason: String,
}

/// Files under `path` may keep an earlier holder's name in their copyright line, because their bytes are frozen
/// (an applied migration's checksum covers its comments).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormerHolder {
    path: String,
    copyright: String,
    #[expect(dead_code, reason = "documentation for the reader of licensing.toml")]
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosedGuard {
    words: Vec<String>,
}

/// The file that holds the guard's word list; the guard does not read it.
const POLICY_FILE: &str = "licensing.toml";

impl Licensing {
    /// Reads `licensing.toml` at the root.
    pub(crate) fn load(root: &Path) -> Result<Self, Vec<String>> {
        let text = std::fs::read_to_string(root.join(POLICY_FILE))
            .map_err(|e| vec![format!("{POLICY_FILE}: {e}")])?;
        Self::parse(&text)
    }

    fn parse(text: &str) -> Result<Self, Vec<String>> {
        toml::from_str(text).map_err(|e| vec![format!("{POLICY_FILE}: {e}")])
    }

    /// The island crate folders, for the layering check's island rule. Island files are not crates,
    /// so the rule does not read them.
    pub(crate) fn island_paths(&self) -> Vec<String> {
        self.island_crate.iter().map(|i| i.path.clone()).collect()
    }

    /// Whether `path` is a source file that needs a header.
    fn needs_header(&self, path: &str) -> bool {
        if self.exempt.iter().any(|e| path.starts_with(&e.path)) {
            return false;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.starts_with("Dockerfile") {
            return true;
        }
        let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
        if ext == "yml" || ext == "yaml" {
            return self.yaml_under.iter().any(|d| path.starts_with(d));
        }
        self.extensions.iter().any(|e| e == ext)
    }

    /// Whether `name` is a holder `path`'s copyright line may name: the policy's, or a former holder's under its path.
    fn holder_ok(&self, path: &str, name: &str) -> bool {
        name == self.copyright
            || self
                .former_holder
                .iter()
                .any(|f| path.starts_with(&f.path) && name == f.copyright)
    }

    /// The identifier `path` must carry: its island file's (exact path), else its island crate's
    /// (folder prefix), else the repository's.
    fn expected(&self, path: &str) -> &str {
        self.island_file
            .iter()
            .find(|i| path == i.path)
            .or_else(|| self.island_crate.iter().find(|i| path.starts_with(&i.path)))
            .map_or(self.identifier.as_str(), |i| i.licence.as_str())
    }

    /// Policy errors that need no file text: entries that match no tracked file, an island file
    /// without a `[[copied]]` entry, and a copy whose identifier differs from its island's.
    fn check_policy(&self, tracked: &[String]) -> Vec<String> {
        let mut errors = Vec::new();
        for i in &self.island_crate {
            if !tracked.iter().any(|p| p.starts_with(&i.path)) {
                errors.push(format!(
                    "{POLICY_FILE}: island crate `{}` matches no file",
                    i.path
                ));
            }
        }
        let exact = |kind: &str, path: &str, errors: &mut Vec<String>| {
            if !tracked.iter().any(|p| p == path) {
                errors.push(format!("{POLICY_FILE}: {kind} `{path}` matches no file"));
            }
        };
        for i in &self.island_file {
            exact("island file", &i.path, &mut errors);
            if !self.copied.iter().any(|c| c.path == i.path) {
                errors.push(format!(
                    "{POLICY_FILE}: island file `{}` has no [[copied]] entry; only a copy keeps \
                     another licence, a new file is {}",
                    i.path, self.identifier
                ));
            }
        }
        for c in &self.copied {
            exact("copied file", &c.path, &mut errors);
            let expected = self.expected(&c.path);
            if c.identifier != expected {
                errors.push(format!(
                    "{POLICY_FILE}: copied file `{}` keeps `{}`, but its header must carry \
                     `{expected}`; add an [[island_file]] entry",
                    c.path, c.identifier
                ));
            }
        }
        errors
    }

    /// Checks one file's text; returns the problem, if any.
    fn check_text(&self, path: &str, text: &str) -> Option<String> {
        let head: Vec<&str> = text.lines().take(5).collect();
        let Some(found) = head.iter().find_map(|l| {
            l.split_once("SPDX-License-Identifier:")
                .map(|(_, id)| strip_comment_end(id))
        }) else {
            return Some(format!(
                "{path}: no SPDX-License-Identifier line in its first five lines"
            ));
        };
        let expected = self.expected(path);
        if found != expected {
            return Some(format!(
                "{path}: SPDX identifier `{found}`, expected `{expected}`"
            ));
        }
        let copyright = head.iter().any(|l| {
            l.split_once("Copyright ").is_some_and(|(_, rest)| {
                let rest = strip_comment_end(rest);
                rest.split_once(' ').is_some_and(|(year, name)| {
                    year.len() == 4
                        && year.bytes().all(|b| b.is_ascii_digit())
                        && self.holder_ok(path, name.trim())
                })
            })
        });
        (!copyright).then(|| {
            format!(
                "{path}: no `Copyright <year> {}` line in its first five lines",
                self.copyright
            )
        })
    }

    /// `cargo xtask licence-headers`.
    pub(crate) fn check_headers(&self, root: &Path) -> Result<(), Vec<String>> {
        let tracked = files::tracked(root)?;
        let mut errors = self.check_policy(&tracked);
        for path in tracked.iter().filter(|p| self.needs_header(p)) {
            let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
            errors.extend(self.check_text(path, &text));
        }
        done("licence-headers", errors)
    }

    /// `cargo xtask closed-guard`: a listed word in any case and with `-` and `_` as one character, the forms a
    /// crate name takes in a manifest (`a-b`) and in code (`a_b::`).
    pub(crate) fn closed_guard(&self, root: &Path) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        for path in files::tracked(root)?
            .iter()
            .filter(|p| p.as_str() != POLICY_FILE)
        {
            // The path first: a file that cannot be read (or is binary) is still named.
            let text = std::fs::read(root.join(path))
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            let (folded_path, folded_text) = (fold_name(path), fold_name(&text));
            for word in self.closed_guard.words.iter().filter(|w| {
                let w = fold_name(w);
                folded_path.contains(&w) || folded_text.contains(&w)
            }) {
                errors.push(format!(
                    "{path}: names `{word}` of the closed repository (P1 boundary rule 1)"
                ));
            }
        }
        done("closed-guard", errors)
    }
}

/// The value after a header marker, without a block comment's closing delimiter
/// (`-->` in `.svelte` and HTML, `*/` in CSS-like files) and the spaces around it.
fn strip_comment_end(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_suffix("-->")
        .or_else(|| value.strip_suffix("*/"))
        .unwrap_or(value)
        .trim_end()
}

fn done(what: &str, errors: Vec<String>) -> Result<(), Vec<String>> {
    if errors.is_empty() {
        println!("{what}: ok");
        Ok(())
    } else {
        Err(errors)
    }
}

/// Lower case, `_` read as `-`: one form for a name however a crate, path or feature spells it.
fn fold_name(text: &str) -> String {
    text.to_lowercase().replace('_', "-")
}

#[cfg(test)]
mod tests {
    use super::Licensing;

    fn policy() -> Licensing {
        let text = std::fs::read_to_string(crate::files::test_root().join("licensing.toml"))
            .unwrap_or_default();
        Licensing::parse(&text).unwrap_or_else(|e| unreachable!("licensing.toml parses: {e:?}"))
    }

    #[test]
    fn agpl_file_with_header_passes() {
        let text = "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026 Krishiv AI\n";
        assert_eq!(
            policy().check_text("crates/platformd/src/main.rs", text),
            None
        );
    }

    #[test]
    fn missing_header_and_wrong_identifier_fail() {
        let p = policy();
        assert!(p.check_text("crates/a/src/lib.rs", "fn x() {}\n").is_some());
        let apache = "// SPDX-License-Identifier: Apache-2.0\n// Copyright 2026 Krishiv AI\n";
        assert!(
            p.check_text("crates/a/src/lib.rs", apache).is_some(),
            "an AGPL file with another identifier"
        );
        let agpl = "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026 Krishiv AI\n";
        assert!(
            p.check_text("xtask/src/layering.rs", agpl).is_some(),
            "an island file with AGPL"
        );
        assert_eq!(
            p.check_text("xtask/src/main.rs", agpl),
            None,
            "a new xtask file next to an island file is AGPL"
        );
        assert!(
            p.check_text(
                "crates/a/src/lib.rs",
                "// SPDX-License-Identifier: AGPL-3.0-only\n"
            )
            .is_some()
        );
    }

    #[test]
    fn block_comment_headers_pass() {
        let p = policy();
        let svelte = "<!-- SPDX-License-Identifier: AGPL-3.0-only -->\n\
                      <!-- Copyright 2026 Krishiv AI -->\n<script></script>\n";
        assert_eq!(p.check_text("ui/src/App.svelte", svelte), None);
        let css =
            "/* SPDX-License-Identifier: AGPL-3.0-only */\n/* Copyright 2026 Krishiv AI */\n";
        assert_eq!(p.check_text("crates/a/src/lib.rs", css), None);
        let wrong =
            "<!-- SPDX-License-Identifier: MIT -->\n<!-- Copyright 2026 Krishiv AI -->\n";
        assert!(p.check_text("ui/src/App.svelte", wrong).is_some());
    }

    #[test]
    fn a_key_after_a_table_is_refused_not_ignored() {
        // `allowed` under `[[exempt]]` belongs to that entry in TOML; the policy refuses it.
        let text =
            format!("{BASE}\n[[exempt]]\npath = \"x\"\nreason = \"y\"\nallowed = [\"MIT\"]\n");
        let text = text.replacen("allowed = []\n", "", 1);
        assert!(Licensing::parse(&text).is_err());
    }

    #[test]
    fn the_guard_names_a_binary_file_by_its_path() {
        let dir = crate::files::scratch_dir("guard");
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status()
            .unwrap_or_else(|e| unreachable!("git: {e}"));
        assert!(git.success());
        std::fs::write(dir.join("secret-word.bin"), [0xff_u8, 0xfe, 0x00])
            .unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(dir.join("blob.bin"), b"\xffsecret-word\xfe")
            .unwrap_or_else(|e| unreachable!("{e}"));
        let p = with("").with_words(&["secret-word"]);
        let errors = p.closed_guard(&dir).err().unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn the_guard_matches_any_case_and_underscores() {
        let dir = crate::files::scratch_dir("guard-fold");
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status()
            .unwrap_or_else(|e| unreachable!("git: {e}"));
        assert!(git.success());
        let files = [
            ("a.rs", "use secret_word_x::Billing;\n"),
            ("b.toml", "features = [\"Secret-Word\"]\n"),
            ("c.md", "nothing closed here\n"),
        ];
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap_or_else(|e| unreachable!("{e}"));
        }
        let p = with("").with_words(&["secret-word"]);
        let errors = p.closed_guard(&dir).err().unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            errors[0].starts_with("a.rs:") && errors[1].starts_with("b.toml:"),
            "{errors:?}"
        );
    }

    #[test]
    fn a_copyright_line_with_a_wide_character_is_reported_not_a_panic() {
        let text =
            "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026\u{a0}Krishiv AI\n";
        assert!(
            policy()
                .check_text("crates/platformd/src/main.rs", text)
                .is_some()
        );
    }

    #[test]
    fn a_former_holder_passes_only_under_its_path() {
        let p = with(
            "[[former_holder]]\npath = \"m/\"\ncopyright = \"Old\"\nreason = \"frozen\"\n",
        );
        let old = "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026 Old\n";
        let new = "// SPDX-License-Identifier: AGPL-3.0-only\n// Copyright 2026 Krishiv AI\n";
        assert!(p.check_text("m/a.rs", old).is_none());
        assert!(p.check_text("m/a.rs", new).is_none());
        assert!(p.check_text("src/a.rs", old).is_some());
    }

    #[test]
    fn which_files_need_a_header() {
        let p = policy();
        assert!(p.needs_header("crates/a/src/lib.rs"));
        assert!(p.needs_header(".github/workflows/ci.yml"));
        assert!(p.needs_header("deploy/Dockerfile.platformd"));
        assert!(!p.needs_header("deploy/compose/compose.yml"));
        assert!(!p.needs_header("openapi.json"));
        assert!(!p.needs_header("Cargo.toml"));
    }

    const BASE: &str = r#"
identifier = "AGPL-3.0-only"
copyright = "Krishiv AI"
extensions = ["rs"]
yaml_under = []
allowed = []
closed_guard = { words = [] }
"#;

    impl Licensing {
        fn with_words(mut self, words: &[&str]) -> Self {
            self.closed_guard.words = words.iter().map(ToString::to_string).collect();
            self
        }
    }

    fn with(extra: &str) -> Licensing {
        Licensing::parse(&format!("{BASE}\n{extra}"))
            .unwrap_or_else(|e| unreachable!("test policy parses: {e:?}"))
    }

    fn tracked(paths: &[&str]) -> Vec<String> {
        paths.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn island_crate_is_a_prefix_island_file_is_exact() {
        let p = with(
            "[[island_crate]]\npath = \"crates/sdk/\"\nlicence = \"Apache-2.0\"\nreason = \"r\"\n\
             [[island_file]]\npath = \"xtask/src/a.rs\"\nlicence = \"Apache-2.0\"\nreason = \"r\"\n\
             [[copied]]\npath = \"xtask/src/a.rs\"\norigin = \"o\"\nidentifier = \"Apache-2.0\"",
        );
        assert_eq!(p.expected("crates/sdk/src/lib.rs"), "Apache-2.0");
        assert_eq!(p.expected("xtask/src/a.rs"), "Apache-2.0");
        assert_eq!(p.expected("xtask/src/a.rs.bak"), "AGPL-3.0-only");
        assert_eq!(p.expected("xtask/src/b.rs"), "AGPL-3.0-only");
        assert_eq!(p.island_paths(), vec!["crates/sdk/".to_string()]);
        assert!(
            p.check_policy(&tracked(&["crates/sdk/src/lib.rs", "xtask/src/a.rs"]))
                .is_empty()
        );
    }

    #[test]
    fn policy_entries_that_match_nothing_fail() {
        let p = with(
            "[[island_crate]]\npath = \"crates/gone/\"\nlicence = \"Apache-2.0\"\nreason = \"r\"\n\
             [[island_file]]\npath = \"x.rs\"\nlicence = \"Apache-2.0\"\nreason = \"r\"\n\
             [[copied]]\npath = \"x.rs\"\norigin = \"o\"\nidentifier = \"Apache-2.0\"",
        );
        let errors = p.check_policy(&tracked(&["y.rs"]));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("island crate `crates/gone/` matches no file"))
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("island file `x.rs` matches no file"))
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("copied file `x.rs` matches no file"))
        );
    }

    #[test]
    fn island_file_needs_a_copied_entry_and_a_copy_needs_its_island() {
        let p = with(
            "[[island_file]]\npath = \"a.rs\"\nlicence = \"Apache-2.0\"\nreason = \"r\"\n\
             [[copied]]\npath = \"b.rs\"\norigin = \"o\"\nidentifier = \"MIT\"",
        );
        let errors = p.check_policy(&tracked(&["a.rs", "b.rs"]));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("island file `a.rs` has no [[copied]] entry"))
        );
        assert!(errors.iter().any(|e| e.contains(
            "copied file `b.rs` keeps `MIT`, but its header must carry `AGPL-3.0-only`"
        )));
    }
}
