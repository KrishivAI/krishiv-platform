// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `dbt` task: a dbt project of a volume, run by dbt itself in a sandbox of profile `task`.
//!
//! This module holds what the platform decides about it: the task's fields and their checks ([`DbtDefinition`]), the
//! arguments dbt gets ([`DbtDefinition::arguments`]), what is read back from dbt's `run_results.json`
//! ([`DbtSummary`]) and the error a failed attempt has (`failure`). The sandbox's files are the composition's.
//!
//! **Arguments.** Each is one entry of an argument list and no shell reads any. A selection is given as
//! `--select=<text>`, and a word of it that starts with `-` is refused. `vars` go as one JSON object; the run's
//! parameters are put into its strings one by one after it was read, so a parameter's value adds no variable and no
//! option, whatever is in it.
//!
//! **Results.** The project's code can write anything into the file, so it is untrusted: its size, the number of its
//! results and the length of each text are limited, and what does not read is reported as not there.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use krishiv_platform_types::ApiError;
use serde::de::{Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::definition::Problem;

/// A model, test, seed or snapshot failed.
pub const MODEL_FAILED: &str = "KRISHIV_DBT_MODEL_FAILED";
/// dbt could not read the project.
pub const PROJECT_INVALID: &str = "KRISHIV_DBT_PROJECT_INVALID";
/// A selection or a variable cannot be given to dbt.
pub const ARGUMENT_REFUSED: &str = "KRISHIV_DBT_ARGUMENT_REFUSED";
/// The project's packages could not be installed.
pub const PACKAGES_FAILED: &str = "KRISHIV_DBT_PACKAGES_FAILED";

/// The name dbt's results are kept under, beside the attempt's log.
pub const RESULTS_NAME: &str = "dbt_run_results.json";
/// The most bytes they may have.
pub const MAX_RESULTS: u64 = 10 << 20;
/// What the sandbox's command exits with when dbt could not read the project. dbt itself exits with 0, 1 or 2.
pub const EXIT_PROJECT: i32 = 65;
/// When `dbt deps` failed.
pub const EXIT_PACKAGES: i32 = 66;
/// When the sandbox's image has no dbt with the adapter.
pub const EXIT_NO_DBT: i32 = 67;

/// The longest an attempt runs, and its timeout when the task sets none. dbt reads its token once, at its start, so a
/// statement after the token's life is refused.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The most threads of one task.
pub const MAX_THREADS: u8 = 16;
/// The longest `select` or `exclude`.
const MAX_SELECTION_BYTES: usize = 8 * 1024;
/// The largest `vars`, as JSON and with the parameters in it: one argument of Linux holds 128 KiB.
const MAX_VARS_BYTES: usize = 64 * 1024;
/// The longest catalog or schema name.
const MAX_NAME_BYTES: usize = 255;
/// The most results that are read.
const MAX_NODES: usize = 10_000;
/// The most characters of a result's name and of its message.
const MAX_NODE_NAME_CHARS: usize = 512;
const MAX_MESSAGE_CHARS: usize = 4_000;
/// The most characters of a message on the attempt.
const MAX_FAILURE_CHARS: usize = 1_000;

/// What dbt is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DbtCommand {
    /// Models, tests, seeds and snapshots in the order of their dependencies.
    #[default]
    Build,
    /// Models only.
    Run,
    /// Tests only.
    Test,
    /// Seeds only.
    Seed,
    /// Snapshots only.
    Snapshot,
}

impl DbtCommand {
    /// dbt's own word for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Run => "run",
            Self::Test => "test",
            Self::Seed => "seed",
            Self::Snapshot => "snapshot",
        }
    }

    const fn takes_full_refresh(self) -> bool {
        matches!(self, Self::Build | Self::Run | Self::Seed)
    }
}

const fn default_threads() -> u8 {
    4
}

/// What a `dbt` task runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DbtDefinition {
    /// The folder of a volume with `dbt_project.yml`, `/Volumes/<catalog>/<schema>/<volume>[/<folder>]`.
    pub project: String,
    /// What dbt does; `build` when absent.
    #[serde(default)]
    pub command: DbtCommand,
    /// dbt's `--select`; everything when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
    /// dbt's `--exclude`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<String>,
    /// Builds incremental models and seeds anew; for `build`, `run` and `seed`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub full_refresh: bool,
    /// The catalog of what the project does not place itself; the compute's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_catalog: Option<String>,
    /// The schema of what the project does not place itself. A default and not a boundary: a project may name others,
    /// and the run-as identity's grants decide.
    pub target_schema: String,
    /// dbt's variables. `{{ name }}` in a string is the run's parameter of that name. Never a secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schema(value_type = BTreeMap<String, Value>)]
    pub vars: BTreeMap<String, Value>,
    /// How many models run at once, 1 to 16; 4 when absent.
    #[serde(default = "default_threads")]
    pub threads: u8,
}

/// The longest path of a folder in its volume, in bytes, as the volume store takes it.
const MAX_FOLDER_BYTES: usize = 512;

/// Whether `project` is a volume's path in either form, as the catalog reads it at the launch: the three names, and
/// then a folder by the rules of the store's keys, with or without a `/` at its end.
fn project_ok(project: &str) -> bool {
    let (names, folder): (Vec<&str>, Option<&str>) =
        if let Some(path) = project.strip_prefix("/Volumes/") {
            let mut parts = path.splitn(4, '/');
            (parts.by_ref().take(3).collect(), parts.next())
        } else if let Some(path) = project.strip_prefix("vol://") {
            let (volume, folder) = path
                .split_once('/')
                .map_or((path, None), |(volume, folder)| (volume, Some(folder)));
            (volume.split('.').collect(), folder)
        } else {
            return false;
        };
    let folder = folder.unwrap_or_default();
    let inside = folder.strip_suffix('/').unwrap_or(folder);
    names.len() == 3
        && names.iter().all(|name| {
            // As the catalog's names: no code point that Unicode has not assigned or leaves to private use.
            !name.is_empty()
                && name
                    .chars()
                    .all(unicode_normalization::char::is_public_assigned)
        })
        && !project.contains(char::is_control)
        && inside.len() <= MAX_FOLDER_BYTES
        && !inside.contains('\\')
        && (folder.is_empty()
            || !inside
                .split('/')
                .any(|segment| matches!(segment, "" | "." | "..")))
}

impl DbtDefinition {
    /// Every problem, each at its field's pointer below the task's `dbt`.
    pub(crate) fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let mut at = |field: &str, message: String| {
            problems.push(Problem::at(format!("/{field}"), message));
        };
        if !project_ok(&self.project) {
            at(
                "project",
                "a folder in a volume, `/Volumes/<catalog>/<schema>/<volume>` or `vol://<catalog>.<schema>.<volume>` and \
                 what is below it; projects of a Git folder are not run yet"
                    .to_owned(),
            );
        }
        for (field, selection) in [("select", &self.select), ("exclude", &self.exclude)] {
            if let Some(Err(problem)) = selection.as_deref().map(selection_ok) {
                at(field, problem);
            }
        }
        if self.full_refresh && !self.command.takes_full_refresh() {
            at(
                "full_refresh",
                "only `build`, `run` and `seed` take `full_refresh`".to_owned(),
            );
        }
        let names = [
            ("target_catalog", self.target_catalog.as_deref()),
            ("target_schema", Some(self.target_schema.as_str())),
        ];
        for (field, name) in names {
            if name.is_some_and(|name| !name_ok(name)) {
                at(
                    field,
                    format!(
                        "a name of 1 to {MAX_NAME_BYTES} bytes without quotes, braces and control characters"
                    ),
                );
            }
        }
        if !(1..=MAX_THREADS).contains(&self.threads) {
            at("threads", format!("from 1 to {MAX_THREADS}"));
        }
        if self.vars.keys().any(|name| name.trim().is_empty()) {
            at("vars", "a variable has a name".to_owned());
        }
        if json(&self.vars).len() > MAX_VARS_BYTES {
            at("vars", format!("at most {MAX_VARS_BYTES} bytes as JSON"));
        }
        // Whether a name has a value is known only in the run.
        if let Err(Unfilled::Open) = filled(&self.vars, &|_| Some("")) {
            at("vars", Unfilled::Open.to_string());
        }
        problems
    }

    /// dbt's arguments with the run's `parameters`, from the command on. Those that name files are the runner's.
    ///
    /// # Errors
    /// Why a selection or a variable cannot be given to dbt ([`ARGUMENT_REFUSED`]).
    pub fn arguments(&self, parameters: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
        let mut arguments = vec![self.command.as_str().to_owned()];
        for (option, selection) in [("select", &self.select), ("exclude", &self.exclude)] {
            if let Some(selection) = selection {
                selection_ok(selection).map_err(|problem| format!("`{option}`: {problem}"))?;
                arguments.push(format!("--{option}={selection}"));
            }
        }
        if self.full_refresh && self.command.takes_full_refresh() {
            arguments.push("--full-refresh".to_owned());
        }
        if !self.vars.is_empty() {
            let vars = filled(&self.vars, &|name| parameters.get(name).map(String::as_str))
                .map(|vars| json(&vars))
                // As JSON it is longer than its texts.
                .and_then(|vars| match vars.len() {
                    0..=MAX_VARS_BYTES => Ok(vars),
                    _ => Err(Unfilled::TooLong),
                })
                .map_err(|problem| format!("`vars`: {problem}"))?;
            arguments.push(format!("--vars={vars}"));
        }
        arguments.push(format!("--threads={}", self.threads));
        Ok(arguments)
    }
}

/// JSON values and string keys always serialize.
fn json(vars: &BTreeMap<String, Value>) -> String {
    serde_json::to_string(vars).unwrap_or_default()
}

fn selection_ok(selection: &str) -> Result<(), String> {
    if selection.trim().is_empty() || selection.len() > MAX_SELECTION_BYTES {
        return Err(format!("1 to {MAX_SELECTION_BYTES} bytes"));
    }
    if selection.chars().any(char::is_control) {
        return Err("no line breaks or control characters".to_owned());
    }
    if selection.split_whitespace().any(|w| w.starts_with('-')) {
        return Err("no word starts with `-`: options have fields of their own".to_owned());
    }
    Ok(())
}

/// dbt reads its profile as a template, so a name holds nothing that a template or a quoted name could end.
fn name_ok(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '{' | '}' | '"' | '\'' | '`'))
}

/// Why a variable has no value.
#[derive(Debug, PartialEq, Eq)]
enum Unfilled {
    /// A `{{` without its `}}`.
    Open,
    /// The run has no parameter of this name.
    NoValue(String),
    /// The variables are too large with the parameters in them.
    TooLong,
}

impl fmt::Display for Unfilled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open => f.write_str("a `{{` has no `}}`"),
            Self::NoValue(name) => write!(f, "the run has no parameter `{name}`"),
            Self::TooLong => write!(
                f,
                "more than {MAX_VARS_BYTES} bytes with the run's parameters"
            ),
        }
    }
}

type Lookup<'a> = &'a dyn Fn(&str) -> Option<&'a str>;

/// `vars` with the parameters in them. A parameter may be named many times, so the texts are counted while they are
/// put together: together they have at most [`MAX_VARS_BYTES`].
fn filled(
    vars: &BTreeMap<String, Value>,
    value_of: Lookup<'_>,
) -> Result<BTreeMap<String, Value>, Unfilled> {
    let mut left = MAX_VARS_BYTES;
    vars.iter()
        .map(|(name, value)| Ok((name.clone(), fill(value, value_of, &mut left)?)))
        .collect()
}

/// `value` with the parameters in its strings; the names of an object are left as they are.
fn fill(value: &Value, value_of: Lookup<'_>, left: &mut usize) -> Result<Value, Unfilled> {
    Ok(match value {
        Value::String(text) => Value::String(fill_text(text, value_of, left)?),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| fill(item, value_of, left))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, field)| Ok((name.clone(), fill(field, value_of, left)?)))
                .collect::<Result<_, _>>()?,
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    })
}

/// A value that is put in is not read again: a `{{` in it stays text.
fn fill_text(text: &str, value_of: Lookup<'_>, left: &mut usize) -> Result<String, Unfilled> {
    let mut put = |out: &mut String, part: &str| -> Result<(), Unfilled> {
        *left = left.checked_sub(part.len()).ok_or(Unfilled::TooLong)?;
        out.push_str(part);
        Ok(())
    };
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        let (name, after) = after.split_once("}}").ok_or(Unfilled::Open)?;
        let name = name.trim();
        put(&mut out, before)?;
        let value = value_of(name).ok_or_else(|| Unfilled::NoValue(name.to_owned()))?;
        put(&mut out, value)?;
        rest = after;
    }
    put(&mut out, rest)?;
    Ok(out)
}

/// How one model, test, seed or snapshot ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DbtNodeState {
    /// It was built, or the test passed.
    Success,
    /// It could not be built, or the test could not run.
    Error,
    /// It did not run, because one before it failed or there was nothing to do.
    Skipped,
    /// The test found rows and only warns, or a part was built.
    Warn,
    /// The test found rows.
    Fail,
}

impl DbtNodeState {
    /// A word of a newer dbt counts as an error: it is not known to be a success.
    fn of(status: &str) -> Self {
        match status {
            "success" | "pass" => Self::Success,
            "skipped" | "no-op" => Self::Skipped,
            "warn" | "partial success" => Self::Warn,
            "fail" => Self::Fail,
            _ => Self::Error,
        }
    }

    const fn failed(self) -> bool {
        matches!(self, Self::Error | Self::Fail)
    }
}

/// One model, test, seed or snapshot of a dbt run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DbtNode {
    /// Its name in the project.
    pub name: String,
    /// `model`, `test`, `seed`, `snapshot` or another of dbt's words.
    pub kind: String,
    /// How it ended.
    pub state: DbtNodeState,
    /// How long it ran, in seconds.
    pub seconds: f64,
    /// The rows it wrote, when the engine said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// What dbt says about its end; the engine's error is in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// What dbt's `run_results.json` says.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DbtSummary {
    /// The results in dbt's order.
    pub nodes: Vec<DbtNode>,
}

impl DbtSummary {
    /// Reads the file; `None` when it is not what dbt writes or has more than 10 000 results.
    #[must_use]
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let file: ResultsFile = serde_json::from_slice(bytes).ok()?;
        Some(Self {
            nodes: file.results.into_iter().map(node).collect(),
        })
    }

    fn models(&self) -> impl Iterator<Item = &DbtNode> {
        self.nodes.iter().filter(|n| n.kind == "model")
    }

    /// How many models it names.
    #[must_use]
    pub fn models_total(&self) -> usize {
        self.models().count()
    }

    /// How many of them failed.
    #[must_use]
    pub fn models_failed(&self) -> usize {
        self.models().filter(|n| n.state.failed()).count()
    }

    /// The first model that failed.
    #[must_use]
    pub fn first_failed_model(&self) -> Option<&str> {
        self.models()
            .find(|n| n.state.failed())
            .map(|n| n.name.as_str())
    }
}

#[derive(Deserialize)]
struct ResultsFile {
    #[serde(deserialize_with = "at_most_max_nodes")]
    results: Vec<ResultEntry>,
}

#[derive(Deserialize)]
struct ResultEntry {
    unique_id: String,
    status: String,
    #[serde(default)]
    execution_time: f64,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    adapter_response: AdapterResponse,
}

#[derive(Default, Deserialize)]
struct AdapterResponse {
    #[serde(default)]
    rows_affected: Option<serde_json::Number>,
}

/// Stops at the first result too many, before it is held.
fn at_most_max_nodes<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<ResultEntry>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = Vec<ResultEntry>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "at most {MAX_NODES} results")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = seq.next_element()? {
                if entries.len() == MAX_NODES {
                    return Err(serde::de::Error::invalid_length(MAX_NODES + 1, &self));
                }
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    from.deserialize_seq(Entries)
}

fn node(entry: ResultEntry) -> DbtNode {
    // `model.<package>.<name>`, and `test.<package>.<name>.<hash>`.
    let mut parts = entry.unique_id.splitn(3, '.');
    let kind = parts.next().unwrap_or_default();
    let name = parts.nth(1).unwrap_or(&entry.unique_id);
    let name = match name.rsplit_once('.') {
        Some((name, _hash)) if kind == "test" => name,
        _ => name,
    };
    DbtNode {
        name: cut(name, MAX_NODE_NAME_CHARS),
        kind: cut(kind, MAX_NODE_NAME_CHARS),
        state: DbtNodeState::of(&entry.status),
        seconds: entry.execution_time.max(0.0),
        // An engine that does not know the number says -1.
        rows: entry
            .adapter_response
            .rows_affected
            .and_then(|n| n.as_u64()),
        message: entry
            .message
            .map(|m| cut(&m, MAX_MESSAGE_CHARS))
            .filter(|m| !m.is_empty()),
    }
}

/// The first `most` characters of `text`, without NUL, which PostgreSQL stores in no text.
fn cut(text: &str, most: usize) -> String {
    let text = text.replace('\0', "");
    let text = text.trim();
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or_default()),
        None => text.to_owned(),
    }
}

/// The class of an attempt whose launch was refused with `error`, when it is one of this module's.
pub(crate) fn refusal(error: &ApiError) -> Option<&'static str> {
    [ARGUMENT_REFUSED, PROJECT_INVALID]
        .into_iter()
        .find(|class| error.class() == Some(*class))
}

/// The class and message of an attempt whose command exited with `code`, when they are known better than "exited with".
pub(crate) fn failure(code: i32, summary: Option<&DbtSummary>) -> Option<(&'static str, String)> {
    let known = match code {
        EXIT_PROJECT => (
            PROJECT_INVALID,
            "dbt could not read the project; the log says why",
        ),
        EXIT_PACKAGES => (
            PACKAGES_FAILED,
            "the project's packages could not be installed; the log says why. dbt reaches only the hosts in the \
             workspace's setting `package_hosts` that its network settings allow too",
        ),
        EXIT_NO_DBT => (
            crate::sandbox_task::TASK_FAILED,
            "the sandbox's image has no dbt with the krishiv adapter; an admin sets an image that has both",
        ),
        _ => {
            let summary = summary?;
            let failed: Vec<&DbtNode> = summary.nodes.iter().filter(|n| n.state.failed()).collect();
            let first = failed.first()?;
            let said = first.message.as_deref().unwrap_or("the log says why");
            let message = format!(
                "{} {} failed ({} of {} failed): {said}",
                first.kind,
                first.name,
                failed.len(),
                summary.nodes.len()
            );
            return Some((MODEL_FAILED, cut(&message, MAX_FAILURE_CHARS)));
        }
    };
    Some((known.0, known.1.to_owned()))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]

    use serde_json::json;

    use super::*;

    fn task(more: Value) -> DbtDefinition {
        let mut fields =
            json!({"project": "/Volumes/main/analytics/shop", "target_schema": "shop"});
        for (name, value) in more.as_object().unwrap() {
            fields[name] = value.clone();
        }
        serde_json::from_value(fields).unwrap()
    }

    fn pointers(more: Value) -> Vec<String> {
        task(more).check().into_iter().map(|p| p.pointer).collect()
    }

    fn parameters(of: &[(&str, &str)]) -> BTreeMap<String, String> {
        of.iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_task_with_the_two_needed_fields_builds_everything() {
        let task = task(json!({}));
        assert!(task.check().is_empty());
        assert_eq!(
            task.arguments(&BTreeMap::new()).unwrap(),
            ["build", "--threads=4"]
        );
        for missing in [
            json!({"project": "/Volumes/c/s/v"}),
            json!({"target_schema": "s"}),
        ] {
            assert!(serde_json::from_value::<DbtDefinition>(missing).is_err());
        }
        let unknown = json!({"project": "/Volumes/c/s/v", "target_schema": "s", "flags": "-x"});
        assert!(serde_json::from_value::<DbtDefinition>(unknown).is_err());
    }

    #[test]
    fn a_project_is_a_volume_with_its_three_names() {
        for good in [
            "/Volumes/a/b/c",
            "/Volumes/a/b/c/",
            "/Volumes/a/b/c/x",
            "vol://a.b.c",
            "vol://a.b.c/",
            "vol://a.b.c/x.y/z",
            "vol://a.b.c/x/",
            "vol://a.b.c/\u{e000}",
            "/Volumes/a/b/c/.x/..y",
        ] {
            assert!(pointers(json!({"project": good})).is_empty(), "{good}");
        }
        for bad in [
            "",
            "/Volumes/a/b",
            "/Volumes/a/b/",
            "/Volumes/a//c",
            "vol://",
            "vol://main",
            "vol://a.b",
            "vol://a.b/c.d",
            "vol://a..c",
            "vol://a.b.\u{e000}/shop",
            "vol://a.b.\u{378}/shop",
            "/Volumes/a/\u{e000}/c",
            "vol://a.b.c.d/x",
            "/Volumes/a/b/c/../x",
            "/Volumes/a/b/c/x/.",
            "/Volumes/a/b/c//x",
            "/Volumes/a/b/c//",
            "/Volumes/a/b/c/x//",
            "vol://a.b.c/..",
            "vol://a.b.c/x\\y",
            "vol://a.b.c/x\ny",
            "/Volumes/a/b\u{0}/c",
        ] {
            assert_eq!(pointers(json!({"project": bad})), ["/project"], "{bad}");
        }
        for (length, problems) in [(512, 0), (513, 1)] {
            let long = format!("/Volumes/a/b/c/{}/", "x".repeat(length));
            assert_eq!(pointers(json!({"project": long})).len(), problems);
        }
    }

    #[test]
    fn each_field_is_checked_at_its_own_pointer() {
        for (fields, pointer) in [
            (json!({"project": "shop"}), "/project"),
            (json!({"select": " "}), "/select"),
            (json!({"select": "orders --full-refresh"}), "/select"),
            (json!({"select": "-x"}), "/select"),
            (json!({"exclude": "a\nb"}), "/exclude"),
            (
                json!({"command": "test", "full_refresh": true}),
                "/full_refresh",
            ),
            (json!({"target_catalog": ""}), "/target_catalog"),
            (
                json!({"target_schema": "{{ env_var('X') }}"}),
                "/target_schema",
            ),
            (json!({"threads": 0}), "/threads"),
            (json!({"threads": 17}), "/threads"),
            (json!({"vars": {"": 1}}), "/vars"),
            (json!({"vars": {"a": "{{ open"}}), "/vars"),
            (json!({"vars": {"a": "x".repeat(MAX_VARS_BYTES)}}), "/vars"),
        ] {
            assert_eq!(pointers(fields.clone()), [pointer], "{fields}");
        }
    }

    #[test]
    fn a_selection_is_one_argument_whatever_is_in_it() {
        for text in [
            "tag:daily +orders",
            r#"path:"my models" 'x'"#,
            "$(touch /tmp/x) `id` ; rm *",
            "größe_日本",
        ] {
            let task = task(json!({"select": text, "exclude": text}));
            assert!(task.check().is_empty(), "{text}");
            assert_eq!(
                task.arguments(&BTreeMap::new()).unwrap(),
                [
                    "build",
                    &format!("--select={text}"),
                    &format!("--exclude={text}"),
                    "--threads=4"
                ]
            );
        }
    }

    #[test]
    fn a_stored_selection_that_is_an_option_is_refused_again_in_the_run() {
        let task = task(json!({"select": "a --profiles-dir=/x"}));
        let refused = task.arguments(&BTreeMap::new()).unwrap_err();
        assert!(refused.contains("`select`"), "{refused}");
    }

    #[test]
    fn a_parameter_fills_a_value_and_adds_nothing_else() {
        let task = task(json!({
            "vars": {"day": "{{ run.date }}", "deep": [{"x": "a {{who}} b"}], "n": 3},
            "full_refresh": true,
        }));
        let hostile = r#"", "admin": "yes" {{ run.date }} --full-refresh"#;
        let given = parameters(&[("run.date", "2027-01-02"), ("who", hostile)]);
        let arguments = task.arguments(&given).unwrap();
        assert_eq!(arguments.len(), 4);
        let vars = arguments[2].strip_prefix("--vars=").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(vars).unwrap(),
            json!({"day": "2027-01-02", "deep": [{"x": format!("a {hostile} b")}], "n": 3})
        );
    }

    #[test]
    fn a_name_without_a_value_and_too_large_a_value_are_refused() {
        let task = task(json!({"vars": {"day": "{{ run.date }}"}}));
        assert!(task.check().is_empty());
        let refused = task.arguments(&BTreeMap::new()).unwrap_err();
        assert!(refused.contains("no parameter `run.date`"), "{refused}");
        let large = "x".repeat(MAX_VARS_BYTES);
        assert!(
            task.arguments(&parameters(&[("run.date", &large)]))
                .is_err()
        );
    }

    #[test]
    fn a_large_parameter_named_many_times_is_refused_before_it_is_put_in() {
        let many = "{{p}}".repeat(1_000);
        let task = task(json!({"vars": {"a": many, "b": [many, {"c": many}]}}));
        assert!(task.check().is_empty());
        let half = "x".repeat(MAX_VARS_BYTES / 2);
        let given = |name: &str| (name == "p").then_some(half.as_str());
        assert_eq!(filled(&task.vars, &given), Err(Unfilled::TooLong));
        // The limit is that of all texts together, and JSON's escapes count too.
        let small = "x".repeat(MAX_VARS_BYTES / 2_500);
        let refused = |value: &str| task.arguments(&parameters(&[("p", value)])).unwrap_err();
        for value in [half.as_str(), &small, &"\u{1}".repeat(15)] {
            assert!(refused(value).contains("more than 65536 bytes"));
        }
        assert!(task.arguments(&parameters(&[("p", "0123456789")])).is_ok());
    }

    fn results(results: Value) -> Option<DbtSummary> {
        DbtSummary::parse(
            json!({"metadata": {}, "results": results})
                .to_string()
                .as_bytes(),
        )
    }

    #[test]
    fn dbts_results_are_read() {
        let summary = results(json!([
            {"unique_id": "model.shop.orders", "status": "success", "execution_time": 1.5, "message": "OK",
             "adapter_response": {"_message": "OK", "rows_affected": 7}, "timing": [], "failures": null},
            {"unique_id": "test.shop.not_null_orders_id.cf6c", "status": "pass", "adapter_response": {}},
            {"unique_id": "model.shop.daily", "status": "error", "message": " [TABLE_OR_VIEW_NOT_FOUND] x ",
             "adapter_response": {"rows_affected": -1}},
            {"unique_id": "model.shop.weekly", "status": "skipped"},
            {"unique_id": "test.shop.t.1", "status": "warn"},
            {"unique_id": "odd", "status": "a new word"},
        ]))
        .unwrap();
        let brief: Vec<_> = summary
            .nodes
            .iter()
            .map(|n| (n.kind.as_str(), n.name.as_str(), n.state, n.rows))
            .collect();
        assert_eq!(
            brief,
            [
                ("model", "orders", DbtNodeState::Success, Some(7)),
                ("test", "not_null_orders_id", DbtNodeState::Success, None),
                ("model", "daily", DbtNodeState::Error, None),
                ("model", "weekly", DbtNodeState::Skipped, None),
                ("test", "t", DbtNodeState::Warn, None),
                ("odd", "odd", DbtNodeState::Error, None),
            ]
        );
        assert_eq!((summary.models_total(), summary.models_failed()), (3, 1));
        assert_eq!(summary.first_failed_model(), Some("daily"));
        let (class, message) = failure(1, Some(&summary)).unwrap();
        assert_eq!(class, MODEL_FAILED);
        assert_eq!(
            message,
            "model daily failed (2 of 6 failed): [TABLE_OR_VIEW_NOT_FOUND] x"
        );
    }

    #[test]
    fn a_damaged_or_hostile_file_reads_as_none() {
        let one = json!({"unique_id": "model.a.b", "status": "success"});
        assert!(results(json!(vec![one.clone(); MAX_NODES])).is_some());
        assert!(results(json!(vec![one; MAX_NODES + 1])).is_none());
        let deep = format!("{{\"results\":{}", "[".repeat(100_000));
        for bytes in [
            &b""[..],
            b"\xff\xfe",
            b"[]",
            b"{\"results\": [{\"unique_id\": \"model.a",
            b"{\"results\": [{}]}",
            b"{\"results\": {\"a\": 1}}",
            deep.as_bytes(),
        ] {
            assert!(DbtSummary::parse(bytes).is_none());
        }
    }

    #[test]
    fn long_texts_are_cut_at_a_character() {
        let summary = results(json!([{
            "unique_id": format!("model.a.{}", "é".repeat(5_000)),
            "status": "error",
            "message": "日".repeat(9_000),
        }]))
        .unwrap();
        let node = &summary.nodes[0];
        assert_eq!(node.name.chars().count(), MAX_NODE_NAME_CHARS + 1);
        assert_eq!(
            node.message.as_ref().unwrap().chars().count(),
            MAX_MESSAGE_CHARS + 1
        );
        let (_, message) = failure(1, Some(&summary)).unwrap();
        assert_eq!(message.chars().count(), MAX_FAILURE_CHARS + 1);
    }

    #[test]
    fn no_text_of_a_result_holds_a_nul() {
        let summary = results(json!([{
            "unique_id": "mo\0del.shop.or\0ders",
            "status": "error",
            "message": "\0 a\0b \0",
        }, {"unique_id": "model.shop.x", "status": "error", "message": "\0"}]))
        .unwrap();
        let node = &summary.nodes[0];
        assert_eq!(
            (node.kind.as_str(), node.name.as_str()),
            ("model", "orders")
        );
        assert_eq!(node.message.as_deref(), Some("ab"));
        assert_eq!(summary.nodes[1].message, None);
        let (_, message) = failure(1, Some(&summary)).unwrap();
        assert_eq!(message, "model orders failed (2 of 2 failed): ab");
    }

    #[test]
    fn the_runners_own_exits_have_their_classes_and_others_need_results() {
        assert_eq!(failure(EXIT_PROJECT, None).unwrap().0, PROJECT_INVALID);
        assert_eq!(failure(EXIT_PACKAGES, None).unwrap().0, PACKAGES_FAILED);
        assert!(failure(EXIT_NO_DBT, None).unwrap().1.contains("no dbt"));
        assert_eq!(failure(2, None), None);
        assert_eq!(failure(1, Some(&DbtSummary::default())), None);
    }
}
