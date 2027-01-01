// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The job definition: what a console save, the API and a developer
//! deploy write as one immutable `job_versions.definition`.
//!
//! Unknown keys are refused, so a typo is an error and not a silently ignored field. [`JobDefinition::check`]
//! finds every problem at once, each with the JSON pointer of the field, for `KRISHIV_JOB_DEFINITION_INVALID` and
//! `KRISHIV_JOB_CYCLE`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::condition::{Expression, Reference};
use crate::cron::{CronError, Schedule};
use crate::model::{OverlapPolicy, RunIf, RunState, TaskKind};
use krishiv_platform_loads::definition::{IngestDefinition, Mode, SchemaChanges};

/// Most tasks in one job.
pub const MAX_TASKS: usize = 100;
/// Most retries of one task.
pub const MAX_RETRIES: u32 = 10;
/// The parameter a `for_each` item has in its attempt.
pub(crate) const ITEM_PARAMETER: &str = "item";
/// The longest list of a `for_each`.
pub(crate) const MAX_ITEMS: usize = 1000;
/// The most items of a `for_each` at once.
const MAX_CONCURRENCY: u32 = 100;
/// Most triggers of one job.
pub const MAX_TRIGGERS: usize = 10;
/// The least `min_interval_seconds` of a file trigger, and its default.
pub const MIN_INTERVAL_SECONDS: u32 = 60;
/// The most: the events a trigger has not read are kept for a day.
/// Half of what the outbox keeps an event, so a stop as long as the rest loses nothing.
pub const MAX_INTERVAL_SECONDS: u32 =
    (krishiv_platform_store::outbox::KEEP_AT_MOST.as_secs() / 2) as u32;
/// Longest `glob`.
pub const MAX_GLOB_CHARS: usize = 256;
/// Failed scheduled runs in a row that pause a job whose definition names no number.
pub const PAUSE_AFTER_FAILURES: u32 = 5;
/// Most failed runs in a row a definition may name: the Sweeper reads that many runs on every pass.
pub const MAX_PAUSE_AFTER_FAILURES: u32 = 100;

/// One job version's definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobDefinition {
    /// The tasks; their `after` lists make a DAG.
    pub tasks: Vec<TaskDefinition>,
    /// The triggers; empty for a job that only runs by hand.
    #[serde(default)]
    pub triggers: Vec<TriggerDefinition>,
    /// Parameters with their defaults; a run's parameters override them by name.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    /// The run's timeout in seconds; none by default.
    #[serde(default)]
    pub timeout_seconds: Option<u32>,
    /// `auto` (the default), `shared:<name>` or `job:<size>`.
    #[serde(default = "auto")]
    pub compute: String,
    /// The job pauses itself after this many failed scheduled runs in a row: [`PAUSE_AFTER_FAILURES`] when absent,
    /// never when 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_after_failures: Option<u32>,
}

fn auto() -> String {
    String::from("auto")
}

fn compute_ok(compute: &str) -> bool {
    compute == "auto"
        || ["shared:", "job:"]
            .iter()
            .any(|p| compute.strip_prefix(p).is_some_and(|name| !name.is_empty()))
}

/// One task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDefinition {
    /// The task's key, unique in the job: `[a-z][a-z0-9_]{0,63}`.
    pub key: String,
    /// What the task runs. (A plain field, not a flattened enum: `serde` cannot refuse unknown keys next to a
    /// flattened field, so each kind's own fields are checked by [`JobDefinition::check`].)
    pub kind: TaskKind,
    /// A `sql` task's statements, run in order in one engine session; parameters are bound by name, never pasted
    /// into the text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<String>,
    /// A `python` task's file in a volume, `/Volumes/<catalog>/<schema>/<volume>/<path>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// A `container` task's image, `<name>@sha256:<64 lower-case hex digits>`: the digest says what runs, whatever
    /// the name points at later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// A `container` task's program and its arguments, run without a shell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// A `condition` task's expression ([`crate::condition`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    /// An `ingest` task's connection, target and streams.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingest: Option<IngestDefinition>,
    /// A `run_job` task's job, its id or its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// A `run_job` task's parameters for the run it starts, over that job's defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// A `for_each` task's list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Items>,
    /// How many of a `for_each` task's items run at once; 1 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    /// A `for_each` task's nested task, run once per item with the item as the parameter `item`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<Box<NestedTask>>,
    /// A `sql` task only: keep the columns and first rows of the last statement's result as the attempt's output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capture_result: bool,
    /// The branch this task is on: each key is a `condition` task of `after`, and the task is `excluded` unless that
    /// condition was the given value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub when: BTreeMap<String, bool>,
    /// The keys of the tasks that end before this one starts.
    #[serde(default)]
    pub after: Vec<String>,
    /// How the tasks of `after` must have ended for this one to run.
    #[serde(default)]
    pub run_if: RunIf,
    /// Retries after a failed attempt (a `lost` attempt uses none).
    #[serde(default)]
    pub retries: u32,
    /// The first retry's wait in seconds; doubled for each later retry.
    #[serde(default = "default_backoff")]
    pub retry_backoff_seconds: u32,
    /// One attempt's timeout in seconds.
    #[serde(default)]
    pub timeout_seconds: Option<u32>,
}

const fn default_backoff() -> u32 {
    30
}

/// A `for_each` task's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Items {
    /// The items as written in the job.
    List(Vec<String>),
    /// A task value of a task in `after`, which must be a list of strings when the run reaches it.
    Value(ItemsValue),
}

/// The task value a `for_each` reads its list from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemsValue {
    /// A task of `after`.
    pub task: String,
    /// The value's name.
    pub value: String,
}

/// The task a `for_each` runs per item. It has no key, `after`, `run_if` or `when`; its attempts are the parent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NestedTask {
    /// `sql` or `run_job`.
    pub kind: TaskKind,
    /// As [`TaskDefinition::statements`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statements: Vec<String>,
    /// As [`TaskDefinition::job`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    /// As [`TaskDefinition::parameters`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    /// As [`TaskDefinition::retries`], for each item on its own.
    #[serde(default)]
    pub retries: u32,
    /// As [`TaskDefinition::retry_backoff_seconds`].
    #[serde(default = "default_backoff")]
    pub retry_backoff_seconds: u32,
    /// As [`TaskDefinition::timeout_seconds`], for each item's attempt.
    #[serde(default)]
    pub timeout_seconds: Option<u32>,
}

impl NestedTask {
    /// The task an item's attempt runs, under the `for_each`'s key.
    pub(crate) fn into_task(self, key: String) -> TaskDefinition {
        TaskDefinition {
            key,
            kind: self.kind,
            statements: self.statements,
            file: None,
            image: None,
            command: Vec::new(),
            expression: None,
            ingest: None,
            job: self.job,
            parameters: self.parameters,
            items: None,
            concurrency: None,
            task: None,
            when: BTreeMap::new(),
            after: Vec::new(),
            run_if: RunIf::default(),
            retries: self.retries,
            retry_backoff_seconds: self.retry_backoff_seconds,
            timeout_seconds: self.timeout_seconds,
            capture_result: false,
        }
    }
}

/// A trigger of this bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerDefinition {
    /// A cron schedule in a time zone.
    Cron {
        /// Five fields, minute first, or six with the seconds first (`crate::cron`).
        expression: String,
        /// An IANA zone name; fires follow its daylight-saving changes.
        time_zone: String,
        /// What a fire does while a run is active.
        #[serde(default = "skip")]
        overlap: OverlapPolicy,
    },
    /// A run of another job of the workspace ended.
    JobFinished {
        /// The other job: its id (`job_…`) or its name. A name is looked up when the trigger is saved first; the
        /// trigger then follows that job, also after a rename, until this field changes or the job is deleted.
        job: String,
        /// The final states that start a run.
        #[serde(default = "succeeded")]
        states: Vec<RunState>,
    },
    /// A file was written through the platform under a volume path. Writes made outside the platform are not seen.
    FileArrived {
        /// `/Volumes/<catalog>/<schema>/<volume>[/<folder>]` or `vol://<catalog>.<schema>.<volume>[/<folder>]`.
        path: String,
        /// Which files under the folder count: `*` and `?` stay within one folder, `**` crosses folders. Without it,
        /// every file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        glob: Option<String>,
        /// The least time between two runs of this trigger; files that arrive sooner start one run later.
        #[serde(default = "min_interval")]
        min_interval_seconds: u32,
    },
}

impl TriggerDefinition {
    /// The `kind` as text.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Cron { .. } => "cron",
            Self::JobFinished { .. } => "job_finished",
            Self::FileArrived { .. } => "file_arrived",
        }
    }
}

const fn min_interval() -> u32 {
    MIN_INTERVAL_SECONDS
}

fn succeeded() -> Vec<RunState> {
    vec![RunState::Succeeded]
}

const fn skip() -> OverlapPolicy {
    OverlapPolicy::Skip
}

/// A problem of a definition, at a JSON pointer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// The field's JSON pointer, as `details` of `KRISHIV_JOB_DEFINITION_INVALID` carries it.
    pub pointer: String,
    /// What is wrong, in the platform's words.
    pub message: String,
    /// Whether this problem is a cycle (`KRISHIV_JOB_CYCLE` instead of the general class).
    pub cycle: bool,
}

impl Problem {
    fn at(pointer: String, message: impl Into<String>) -> Self {
        Self {
            pointer,
            message: message.into(),
            cycle: false,
        }
    }
}

/// The problems of a `for_each` task's own fields, and of those fields on any other kind.
fn check_for_each(i: usize, task: &TaskDefinition, problems: &mut Vec<Problem>) {
    let mut at = |field: &str, message: String| {
        problems.push(Problem::at(format!("/tasks/{i}/{field}"), message));
    };
    if task.kind != TaskKind::ForEach {
        let kind = task.kind.as_str();
        if task.concurrency.is_some() {
            at("concurrency", format!("a {kind} task has no `concurrency`"));
        }
        if task.task.is_some() {
            at("task", format!("a {kind} task has no `task`"));
        }
        return;
    }
    // Items start when a task before it ends.
    if task.after.is_empty() {
        at(
            "after",
            String::from("a for_each task follows at least one task"),
        );
    }
    // The parent runs nothing itself; the nested task has the retries and the timeout.
    if task.retries > 0 {
        at("retries", String::from("set `retries` on the nested task"));
    }
    if task.timeout_seconds.is_some() {
        at(
            "timeout_seconds",
            String::from("set `timeout_seconds` on the nested task"),
        );
    }
    if task
        .concurrency
        .is_some_and(|c| !(1..=MAX_CONCURRENCY).contains(&c))
    {
        at("concurrency", format!("from 1 to {MAX_CONCURRENCY}"));
    }
    match &task.items {
        Some(Items::List(items)) if items.len() > MAX_ITEMS => {
            at("items", format!("at most {MAX_ITEMS} items"));
        }
        Some(Items::Value(from)) if !task.after.contains(&from.task) => {
            at(
                "items/task",
                String::from("the value is read from a task of `after`"),
            );
        }
        _ => {}
    }
    let Some(nested) = &task.task else {
        at("task", String::from("a for_each task needs `task`"));
        return;
    };
    let needed = match nested.kind {
        TaskKind::Sql => "statements",
        TaskKind::RunJob => "job",
        TaskKind::Python
        | TaskKind::Condition
        | TaskKind::ForEach
        | TaskKind::Container
        | TaskKind::PipelineRefresh
        | TaskKind::Ingest => {
            at(
                "task/kind",
                String::from("the nested task is `sql` or `run_job`"),
            );
            return;
        }
    };
    for (field, given) in [
        ("statements", !nested.statements.is_empty()),
        ("job", nested.job.is_some()),
    ] {
        if given != (field == needed) {
            let verb = if given { "has no" } else { "needs" };
            at(
                &format!("task/{field}"),
                format!("a {} task {verb} `{field}`", nested.kind.as_str()),
            );
        }
    }
    if nested.kind != TaskKind::RunJob && !nested.parameters.is_empty() {
        at(
            "task/parameters",
            format!("a {} task has no `parameters`", nested.kind.as_str()),
        );
    }
    // The item is that parameter; a value given here would replace it in every child run.
    if nested.parameters.contains_key(ITEM_PARAMETER) {
        at(
            "task/parameters/item",
            String::from("`item` is the parameter the item has"),
        );
    }
    if nested.retries > MAX_RETRIES {
        at("task/retries", format!("at most {MAX_RETRIES} retries"));
    }
    if nested.timeout_seconds == Some(0) {
        at(
            "task/timeout_seconds",
            String::from("a timeout is at least 1 second"),
        );
    }
}

/// The longest image name (with its tag) a `container` task takes, as registries allow.
const MAX_IMAGE_NAME: usize = 255;
/// The most arguments of a `container` task's `command`, and their bytes in total.
const MAX_COMMAND_ARGS: usize = 256;
const MAX_COMMAND_BYTES: usize = 64 * 1024;

/// The name and digest of a `container` task's `image`, when it is pinned by digest and the name is an image
/// reference. The name reaches the container engine's API path, so anything else is refused.
pub(crate) fn pinned_image(image: &str) -> Option<(&str, &str)> {
    let (name, digest) = image.split_once('@')?;
    let hex = digest.strip_prefix("sha256:")?;
    let hex_ok = hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (image_name(name) && hex_ok).then_some((name, digest))
}

/// Whether `name` is `[host[:port]/]path[/path...][:tag]`.
fn image_name(name: &str) -> bool {
    if name.len() > MAX_IMAGE_NAME {
        return false;
    }
    let last_slash = name.rfind('/').map_or(0, |i| i + 1);
    let (repository, tag) = match name.get(last_slash..).and_then(|l| l.find(':')) {
        Some(colon) => {
            let (repository, tag) = name.split_at(last_slash + colon);
            (repository, tag.strip_prefix(':'))
        }
        None => (name, None),
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let tag_ok = tag.is_none_or(|t| {
        t.len() <= 128 && t.starts_with(word) && t.chars().all(|c| word(c) || c == '.' || c == '-')
    });
    let lower = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let part_ok = |p: &str| {
        p.starts_with(lower)
            && p.ends_with(lower)
            && !p.contains("..")
            && p.chars().all(|c| lower(c) || matches!(c, '.' | '_' | '-'))
    };
    let host_ok = |h: &str| {
        let (host, port) = h.split_once(':').unwrap_or((h, "1"));
        host.starts_with(|c: char| c.is_ascii_alphanumeric())
            && !host.contains("..")
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
            && !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
    };
    let path = match repository.split_once('/') {
        Some((host, path)) if host.contains(['.', ':']) || host == "localhost" => {
            if !host_ok(host) {
                return false;
            }
            path
        }
        _ => repository,
    };
    tag_ok && path.split('/').all(part_ok)
}

/// Whether `path` is written as a file in a volume: the volume's three names, and a path in it. Whether it is there is
/// known only when it is read.
fn in_volume(path: &str) -> bool {
    let (names, file): (Vec<&str>, &str) = if let Some(body) = path.strip_prefix("/Volumes/") {
        let mut parts = body.splitn(4, '/');
        (
            parts.by_ref().take(3).collect(),
            parts.next().unwrap_or_default(),
        )
    } else if let Some((head, file)) = path
        .strip_prefix("vol://")
        .and_then(|body| body.split_once('/'))
    {
        (head.split('.').collect(), file)
    } else {
        return false;
    };
    names.len() == 3
        && names.iter().all(|name| !name.is_empty())
        && !file.is_empty()
        && !file.ends_with('/')
}

/// The problems of a `container` task's `image` and `command`, and of `command` on any other kind. A missing
/// `image`, and an `image` on another kind, are found with the other kinds' fields.
fn check_container(i: usize, task: &TaskDefinition, problems: &mut Vec<Problem>) {
    let mut at = |field: &str, message: String| {
        problems.push(Problem::at(format!("/tasks/{i}/{field}"), message));
    };
    if task.kind != TaskKind::Container {
        if !task.command.is_empty() {
            at(
                "command",
                format!("a {} task has no `command`", task.kind.as_str()),
            );
        }
        return;
    }
    if task
        .image
        .as_deref()
        .is_some_and(|image| pinned_image(image).is_none())
    {
        at(
            "image",
            String::from("`image` is `<name>@sha256:<64 lower-case hex digits>`"),
        );
    }
    if task.command.first().is_none_or(String::is_empty) {
        at(
            "command",
            String::from("a container task needs the program to run in `command`"),
        );
    } else if task.command.iter().any(|arg| arg.contains('\0')) {
        at(
            "command",
            String::from("`command` cannot hold a NUL character"),
        );
    } else if task.command.len() > MAX_COMMAND_ARGS
        || task.command.iter().map(String::len).sum::<usize>() > MAX_COMMAND_BYTES
    {
        at(
            "command",
            format!(
                "`command` is at most {MAX_COMMAND_ARGS} arguments and {MAX_COMMAND_BYTES} bytes"
            ),
        );
    }
}

/// The task key of the attempts of item `n` of the `for_each` task `key`; `.` is in no key a job may name.
pub(crate) fn item_key(key: &str, n: usize) -> String {
    format!("{key}.{n}")
}

/// The `for_each` task and item of an [`item_key`].
pub(crate) fn split_item_key(key: &str) -> Option<(&str, usize)> {
    let (key, n) = key.split_once('.')?;
    Some((key, n.parse().ok()?))
}

/// A key an attempt can have: a task's, or an [`item_key`].
pub(crate) fn attempt_key_ok(key: &str) -> bool {
    key_ok(split_item_key(key).map_or(key, |(name, _)| name))
}

/// What a valid `ingest` task asks for that no task does yet, each with its pointer below `ingest`.
fn not_loaded_yet(ingest: &IngestDefinition) -> Vec<(String, &'static str)> {
    let mut found = Vec::new();
    if ingest.source.connection.is_some() {
        found.push((
            "/source/connection".to_owned(),
            "loads from a connection are not run yet; register its database as a catalog and name the `catalog`",
        ));
    }
    for (i, stream) in ingest.streams.iter().enumerate() {
        if stream.mode == Mode::Append && ingest.source.volume.is_some() {
            found.push((
                format!("/streams/{i}/mode"),
                "`append` is not run yet for files; use `full`",
            ));
        }
        if stream.overlap.is_some() {
            found.push((
                format!("/streams/{i}/overlap"),
                "`overlap` is not run yet; use `late_rows: accepted`, or `full` when no row may be missed",
            ));
        }
    }
    if ingest.schema_changes == SchemaChanges::Rescue {
        found.push((
            "/schema_changes".to_owned(),
            "`rescue` is not available yet; use `add` or `fail`",
        ));
    }
    found
}

impl JobDefinition {
    /// The retries and backoff seconds of the attempts under `key`: a task's, or for an item its nested task's.
    pub(crate) fn retry_policy(&self, key: &str) -> Option<(u32, u32)> {
        let (name, item) = match split_item_key(key) {
            Some((name, _)) => (name, true),
            None => (key, false),
        };
        let task = self.tasks.iter().find(|t| t.key == name)?;
        if item {
            let nested = task.task.as_deref()?;
            Some((nested.retries, nested.retry_backoff_seconds))
        } else {
            Some((task.retries, task.retry_backoff_seconds))
        }
    }
}

pub(crate) fn key_ok(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && key.len() <= 64
}

impl JobDefinition {
    /// Every problem of the definition; empty when it can be saved. A cron trigger has the
    /// problems `crate::cron` finds in it.
    #[must_use]
    pub fn check(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if self.tasks.is_empty() {
            problems.push(Problem::at(
                String::from("/tasks"),
                "a job has at least one task",
            ));
        }
        if self.tasks.len() > MAX_TASKS {
            problems.push(Problem::at(
                String::from("/tasks"),
                format!("a job has at most {MAX_TASKS} tasks"),
            ));
        }
        if self.triggers.len() > MAX_TRIGGERS {
            problems.push(Problem::at(
                String::from("/triggers"),
                format!("a job has at most {MAX_TRIGGERS} triggers"),
            ));
        }
        if self.timeout_seconds == Some(0) {
            problems.push(Problem::at(
                String::from("/timeout_seconds"),
                "a timeout is at least 1 second",
            ));
        }
        if !compute_ok(&self.compute) {
            problems.push(Problem::at(
                String::from("/compute"),
                "`compute` is `auto`, `shared:<name>` or `job:<size>`",
            ));
        }
        let mut seen = BTreeSet::new();
        for (i, task) in self.tasks.iter().enumerate() {
            if task.capture_result && task.kind != TaskKind::Sql {
                problems.push(Problem::at(
                    format!("/tasks/{i}/capture_result"),
                    "only a `sql` task keeps a result",
                ));
            }
            if !key_ok(&task.key) {
                problems.push(Problem::at(
                    format!("/tasks/{i}/key"),
                    "a task key is [a-z][a-z0-9_]{0,63}",
                ));
            }
            if !seen.insert(task.key.as_str()) {
                problems.push(Problem::at(
                    format!("/tasks/{i}/key"),
                    "the key is used by an earlier task",
                ));
            }
            if task.retries > MAX_RETRIES {
                problems.push(Problem::at(
                    format!("/tasks/{i}/retries"),
                    format!("at most {MAX_RETRIES} retries"),
                ));
            }
            if task.timeout_seconds == Some(0) {
                problems.push(Problem::at(
                    format!("/tasks/{i}/timeout_seconds"),
                    "a timeout is at least 1 second",
                ));
            }
            if task.kind == TaskKind::Python
                && task.file.as_deref().is_some_and(|file| !in_volume(file))
            {
                problems.push(Problem::at(
                    format!("/tasks/{i}/file"),
                    "a file in a volume (`/Volumes/…`); files of a Git folder are not run yet",
                ));
            }
            if let Some(ingest) = &task.ingest {
                problems.extend(
                    not_loaded_yet(ingest)
                        .into_iter()
                        .map(|(pointer, message)| {
                            Problem::at(format!("/tasks/{i}/ingest{pointer}"), message)
                        }),
                );
                problems.extend(
                    ingest
                        .check()
                        .into_iter()
                        .map(|p| Problem::at(format!("/tasks/{i}/ingest{}", p.pointer), p.message)),
                );
            }
            if task.after.is_empty() && task.run_if != RunIf::default() {
                problems.push(Problem::at(
                    format!("/tasks/{i}/run_if"),
                    "`run_if` needs the tasks it reads in `after`",
                ));
            }
            if task.kind == TaskKind::PipelineRefresh {
                problems.push(Problem::at(
                    format!("/tasks/{i}/kind"),
                    "a pipeline's run is started from the pipeline, not from a job",
                ));
            }
            let needed = match task.kind {
                TaskKind::PipelineRefresh => "",
                TaskKind::Sql => "statements",
                TaskKind::Python => "file",
                TaskKind::Condition => "expression",
                TaskKind::Ingest => "ingest",
                TaskKind::RunJob => "job",
                TaskKind::ForEach => "items",
                TaskKind::Container => "image",
            };
            for (field, given) in [
                ("statements", !task.statements.is_empty()),
                ("file", task.file.is_some()),
                ("image", task.image.is_some()),
                ("expression", task.expression.is_some()),
                ("ingest", task.ingest.is_some()),
                ("job", task.job.is_some()),
                ("items", task.items.is_some()),
            ] {
                if given != (field == needed) {
                    let verb = if given { "has no" } else { "needs" };
                    problems.push(Problem::at(
                        format!("/tasks/{i}/{field}"),
                        format!(
                            "{} {} task {verb} `{field}`",
                            if task.kind == TaskKind::Ingest {
                                "an"
                            } else {
                                "a"
                            },
                            task.kind.as_str()
                        ),
                    ));
                }
            }
            if task.kind != TaskKind::RunJob && !task.parameters.is_empty() {
                problems.push(Problem::at(
                    format!("/tasks/{i}/parameters"),
                    format!("a {} task has no `parameters`", task.kind.as_str()),
                ));
            }
        }
        for (i, task) in self.tasks.iter().enumerate() {
            for (j, up) in task.after.iter().enumerate() {
                if !seen.contains(up.as_str()) {
                    problems.push(Problem::at(
                        format!("/tasks/{i}/after/{j}"),
                        "no task has this key",
                    ));
                } else if *up == task.key {
                    problems.push(Problem {
                        cycle: true,
                        ..Problem::at(
                            format!("/tasks/{i}/after/{j}"),
                            "a task cannot follow itself",
                        )
                    });
                }
            }
        }
        for (i, task) in self.tasks.iter().enumerate() {
            self.check_branches(i, task, &mut problems);
            check_for_each(i, task, &mut problems);
            check_container(i, task, &mut problems);
        }
        if self.parameters.contains_key(ITEM_PARAMETER)
            && self.tasks.iter().any(|t| t.kind == TaskKind::ForEach)
        {
            problems.push(Problem::at(
                String::from("/parameters/item"),
                "a job with a for_each task has no parameter `item`",
            ));
        }
        for (i, trigger) in self.triggers.iter().enumerate() {
            match trigger {
                TriggerDefinition::Cron {
                    expression,
                    time_zone,
                    ..
                } => {
                    if let Err(e) = Schedule::parse(expression, time_zone) {
                        let field = match e {
                            CronError::Zone => "time_zone",
                            _ => "expression",
                        };
                        problems.push(Problem::at(format!("/triggers/{i}/{field}"), e.to_string()));
                    }
                }
                TriggerDefinition::FileArrived {
                    path,
                    glob,
                    min_interval_seconds,
                } => {
                    if !in_volume(path) {
                        problems.push(Problem::at(
                            format!("/triggers/{i}/path"),
                            "a volume path (`/Volumes/…`); outside locations cannot be watched yet",
                        ));
                    }
                    if glob
                        .as_ref()
                        .is_some_and(|g| g.is_empty() || g.chars().count() > MAX_GLOB_CHARS)
                    {
                        problems.push(Problem::at(
                            format!("/triggers/{i}/glob"),
                            format!("1 to {MAX_GLOB_CHARS} characters"),
                        ));
                    }
                    if !(MIN_INTERVAL_SECONDS..=MAX_INTERVAL_SECONDS).contains(min_interval_seconds)
                    {
                        problems.push(Problem::at(
                            format!("/triggers/{i}/min_interval_seconds"),
                            format!("{MIN_INTERVAL_SECONDS} to {MAX_INTERVAL_SECONDS}"),
                        ));
                    }
                }
                TriggerDefinition::JobFinished { job, states } => {
                    if job.trim().is_empty() {
                        problems.push(Problem::at(
                            format!("/triggers/{i}/job"),
                            "names the job to follow",
                        ));
                    }
                    if states.is_empty() {
                        problems.push(Problem::at(
                            format!("/triggers/{i}/states"),
                            "at least one state",
                        ));
                    }
                    for (j, state) in states.iter().enumerate() {
                        if !state.is_final() || *state == RunState::Skipped {
                            problems.push(Problem::at(
                                format!("/triggers/{i}/states/{j}"),
                                format!("a run does not end `{}`", state.as_str()),
                            ));
                        }
                    }
                }
            }
        }
        if self
            .pause_after_failures
            .is_some_and(|n| n > MAX_PAUSE_AFTER_FAILURES)
        {
            problems.push(Problem::at(
                String::from("/pause_after_failures"),
                format!("at most {MAX_PAUSE_AFTER_FAILURES}; 0 turns the pause off"),
            ));
        }
        // The cycle search assumes unique, known keys: it runs only on an otherwise valid graph.
        if problems.is_empty()
            && let Some(i) = self.first_in_cycle()
        {
            problems.push(Problem {
                pointer: format!("/tasks/{i}/after"),
                message: String::from("the tasks' `after` lists make a cycle through this task"),
                cycle: true,
            });
        }
        problems
    }

    /// The index of a task on a cycle (Kahn's algorithm over the known keys), if any.
    fn first_in_cycle(&self) -> Option<usize> {
        let index: BTreeMap<&str, usize> = self
            .tasks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.key.as_str(), i))
            .collect();
        let mut waiting: Vec<usize> = self
            .tasks
            .iter()
            .map(|t| {
                t.after
                    .iter()
                    .filter(|u| index.contains_key(u.as_str()) && **u != t.key)
                    .count()
            })
            .collect();
        let mut ready: Vec<usize> = waiting
            .iter()
            .enumerate()
            .filter(|(_, n)| **n == 0)
            .map(|(i, _)| i)
            .collect();
        let mut done = 0;
        while let Some(i) = ready.pop() {
            done += 1;
            let Some(done_key) = self.tasks.get(i).map(|t| t.key.as_str()) else {
                continue;
            };
            for (j, t) in self.tasks.iter().enumerate() {
                // Each `after` entry naming the finished task counts once, as `waiting` counted it.
                let edges = t
                    .after
                    .iter()
                    .filter(|u| *u == done_key && t.key != done_key)
                    .count();
                if edges > 0
                    && let Some(n) = waiting.get_mut(j)
                {
                    *n = n.saturating_sub(edges);
                    if *n == 0 {
                        ready.push(j);
                    }
                }
            }
        }
        if done == self.tasks.len() {
            return None;
        }
        // A task left over may only follow the cycle: walk back through left-over tasks until one repeats.
        let left = |i: usize| waiting.get(i).is_some_and(|n| *n > 0);
        let mut at = waiting.iter().position(|n| *n > 0)?;
        let mut seen = BTreeSet::new();
        while seen.insert(at) {
            at = self
                .tasks
                .get(at)?
                .after
                .iter()
                .filter_map(|u| index.get(u.as_str()).copied())
                .find(|&j| j != at && left(j))?;
        }
        Some(at)
    }

    /// The problems of a task's `when`, and of a `condition` task's own fields.
    fn check_branches(&self, i: usize, task: &TaskDefinition, problems: &mut Vec<Problem>) {
        for up in task.when.keys() {
            let condition = self
                .tasks
                .iter()
                .any(|t| t.key == *up && t.kind == TaskKind::Condition);
            if !condition || !task.after.contains(up) {
                problems.push(Problem::at(
                    format!("/tasks/{i}/when/{up}"),
                    "`when` names a `condition` task of `after`",
                ));
            }
        }
        if task.kind != TaskKind::Condition {
            return;
        }
        // A root condition would have to be decided by the transaction that inserts the run.
        if task.after.is_empty() {
            problems.push(Problem::at(
                format!("/tasks/{i}/after"),
                "a condition task follows at least one task",
            ));
        }
        if task.retries > 0 {
            problems.push(Problem::at(
                format!("/tasks/{i}/retries"),
                "a condition task has no retries",
            ));
        }
        if task.timeout_seconds.is_some() {
            problems.push(Problem::at(
                format!("/tasks/{i}/timeout_seconds"),
                "a condition task has no timeout",
            ));
        }
        let Some(text) = &task.expression else { return };
        let pointer = format!("/tasks/{i}/expression");
        let expression = match Expression::parse(text) {
            Ok(expression) => expression,
            Err(e) => {
                problems.push(Problem::at(pointer, e.to_string()));
                return;
            }
        };
        for reference in expression.references() {
            let wrong = match reference {
                Reference::Parameter(name) if !self.parameters.contains_key(name.as_str()) => {
                    format!("`params.{name}` is not a parameter of the job")
                }
                Reference::State(up) | Reference::Value { task: up, .. }
                    if !task.after.iter().any(|a| a == up.as_str()) =>
                {
                    format!("`tasks.{up}` is not in `after`")
                }
                _ => continue,
            };
            problems.push(Problem::at(pointer.clone(), wrong));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn sql(key: &str, after: &[&str]) -> TaskDefinition {
        TaskDefinition {
            key: String::from(key),
            kind: TaskKind::Sql,
            statements: vec![String::from("SELECT 1")],
            file: None,
            image: None,
            command: Vec::new(),
            expression: None,
            ingest: None,
            job: None,
            parameters: BTreeMap::new(),
            items: None,
            concurrency: None,
            task: None,
            capture_result: false,
            when: BTreeMap::new(),
            after: after.iter().map(|s| String::from(*s)).collect(),
            run_if: RunIf::AllSucceeded,
            retries: 0,
            retry_backoff_seconds: 30,
            timeout_seconds: None,
        }
    }

    fn problem_pointers(def: JobDefinition) -> Vec<String> {
        def.check().into_iter().map(|p| p.pointer).collect()
    }

    #[test]
    fn an_ingest_task_loads_from_a_volume_or_a_catalog_and_no_connection_yet() {
        let problems = |ingest: serde_json::Value| {
            let mut task = sql("load", &[]);
            task.kind = TaskKind::Ingest;
            task.statements.clear();
            task.ingest = serde_json::from_value(ingest).ok();
            problem_pointers(job(vec![task]))
        };
        let file = |mode: &str| serde_json::json!({"table": "orders", "path": "o.csv", "format": "csv", "mode": mode, "cursor": "id"});
        assert_eq!(
            problems(serde_json::json!({
                "source": {"volume": "main.raw.drop"},
                "into": "main.raw",
                "streams": [{"table": "orders", "path": "o.csv", "format": "csv", "mode": "full"}],
            })),
            Vec::<String>::new()
        );
        assert_eq!(
            problems(serde_json::json!({
                "source": {"connection": "warehouse"},
                "into": "main",
                "streams": [{"table": "public.orders", "mode": "full"}],
            })),
            ["/tasks/0/ingest/source/connection", "/tasks/0/ingest/into"]
        );
        let copy = |stream: serde_json::Value| {
            problems(serde_json::json!({
                "source": {"catalog": "crm"}, "into": "main.raw", "streams": [stream],
            }))
        };
        assert_eq!(
            copy(serde_json::json!({
                "table": "public.orders", "mode": "append", "cursor": "id", "late_rows": "accepted",
            })),
            Vec::<String>::new()
        );
        assert_eq!(
            copy(serde_json::json!({
                "table": "public.orders", "mode": "append", "cursor": "id", "overlap": {"count": 5}, "key": ["id"],
            })),
            ["/tasks/0/ingest/streams/0/overlap"]
        );
        let unread = problems(serde_json::json!({
            "source": {"volume": "main.raw.drop"},
            "into": "main.raw",
            "streams": [file("append")],
            "schema_changes": "rescue",
        }));
        assert!(
            [
                "/tasks/0/ingest/streams/0/mode",
                "/tasks/0/ingest/schema_changes"
            ]
            .iter()
            .all(|pointer| unread.iter().any(|p| p == pointer)),
            "{unread:?}"
        );
    }

    #[test]
    fn only_an_ingest_task_has_ingest() {
        let mut task = sql("load", &[]);
        task.kind = TaskKind::Ingest;
        task.statements.clear();
        assert_eq!(problem_pointers(job(vec![task])), ["/tasks/0/ingest"]);
    }

    fn job(tasks: Vec<TaskDefinition>) -> JobDefinition {
        JobDefinition {
            tasks,
            triggers: Vec::new(),
            parameters: BTreeMap::new(),
            timeout_seconds: None,
            compute: auto(),
            pause_after_failures: None,
        }
    }

    #[test]
    fn a_cycle_is_reported_at_a_task_on_it_not_at_one_that_follows_it() {
        let def = job(vec![
            sql("report", &["a"]),
            sql("a", &["b"]),
            sql("b", &["a"]),
        ]);
        assert!(matches!(def.first_in_cycle(), Some(1 | 2)));
    }

    #[test]
    fn run_if_needs_a_task_to_follow() {
        let mut alert = sql("alert", &["load"]);
        alert.run_if = RunIf::AnyFailed;
        assert!(
            job(vec![sql("load", &[]), alert.clone()])
                .check()
                .is_empty()
        );
        alert.after.clear();
        let problems = job(vec![alert]).check();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].pointer, "/tasks/0/run_if");
    }

    #[test]
    fn a_condition_and_when_are_checked_where_they_are_wrong() {
        let condition = |expression: &str| {
            let mut task = sql("gate", &["load"]);
            task.kind = TaskKind::Condition;
            task.statements.clear();
            task.expression = Some(String::from(expression));
            task
        };
        let branch = |on: &str, after: &[&str]| {
            let mut task = sql("alert", after);
            task.when = BTreeMap::from([(String::from(on), true)]);
            task
        };
        let pointers = |tasks: Vec<TaskDefinition>| -> Vec<String> {
            job(tasks).check().into_iter().map(|p| p.pointer).collect()
        };
        let good = condition("tasks.load.state == 'succeeded'");
        let load = sql("load", &[]);
        assert!(pointers(vec![load.clone(), good.clone(), branch("gate", &["gate"])]).is_empty());
        // `when` names a condition task of `after`.
        assert_eq!(
            pointers(vec![load.clone(), good.clone(), branch("gate", &["load"])]),
            ["/tasks/2/when/gate"]
        );
        assert_eq!(
            pointers(vec![load.clone(), branch("load", &["load"])]),
            ["/tasks/1/when/load"]
        );
        for expression in ["1 +", "params.nope == 'x'", "tasks.other.state == 'failed'"] {
            assert_eq!(
                pointers(vec![load.clone(), condition(expression)]),
                ["/tasks/1/expression"],
                "{expression}"
            );
        }
        let mut retried = good.clone();
        retried.retries = 1;
        assert_eq!(pointers(vec![load.clone(), retried]), ["/tasks/1/retries"]);
        let mut rootless = condition("true");
        rootless.after.clear();
        assert_eq!(pointers(vec![rootless]), ["/tasks/0/after"]);
    }

    #[test]
    fn a_for_each_is_checked_where_it_is_wrong() -> Result<(), serde_json::Error> {
        let each = |extra: Value| -> Result<Vec<String>, serde_json::Error> {
            let mut task = json!({"key": "each", "kind": "for_each", "after": ["load"], "items": ["a", "b"],
                "task": {"kind": "sql", "statements": ["SELECT :item"]}});
            if let (Some(task), Value::Object(extra)) = (task.as_object_mut(), extra) {
                task.extend(extra);
            }
            let each = serde_json::from_value(task)?;
            Ok(job(vec![sql("load", &[]), each])
                .check()
                .into_iter()
                .map(|p| p.pointer)
                .collect())
        };
        assert!(each(json!({}))?.is_empty());
        assert!(
            each(json!({"items": {"task": "load", "value": "days"}, "concurrency": 100}))?
                .is_empty()
        );
        for (extra, pointer) in [
            (
                json!({"items": {"task": "other", "value": "days"}}),
                "items/task",
            ),
            (json!({"items": vec!["a"; 1001]}), "items"),
            (json!({"concurrency": 0}), "concurrency"),
            (json!({"concurrency": 101}), "concurrency"),
            (json!({"after": [], "items": []}), "after"),
            (json!({"retries": 1}), "retries"),
            (json!({"timeout_seconds": 5}), "timeout_seconds"),
            (json!({"task": null}), "task"),
            (json!({"task": {"kind": "condition"}}), "task/kind"),
            (json!({"task": {"kind": "sql"}}), "task/statements"),
            (
                json!({"task": {"kind": "run_job", "job": "j", "parameters": {"item": "x"}}}),
                "task/parameters/item",
            ),
            (
                json!({"task": {"kind": "run_job", "job": "j", "retries": 11}}),
                "task/retries",
            ),
        ] {
            assert_eq!(each(extra)?, [format!("/tasks/1/{pointer}")], "{pointer}");
        }
        let each =
            serde_json::from_value(json!({"key": "each", "kind": "for_each", "after": ["load"],
            "items": ["a"], "task": {"kind": "sql", "statements": ["SELECT :item"]}}))?;
        let mut shadowed = job(vec![sql("load", &[]), each]);
        shadowed
            .parameters
            .insert("item".to_owned(), "x".to_owned());
        assert_eq!(shadowed.check()[0].pointer, "/parameters/item");
        let mut other = sql("load", &[]);
        other.concurrency = Some(2);
        assert_eq!(job(vec![other]).check()[0].pointer, "/tasks/0/concurrency");
        Ok(())
    }

    #[test]
    fn a_three_task_dag_is_valid() {
        let def = job(vec![
            sql("load", &[]),
            sql("clean", &["load"]),
            sql("report", &["load", "clean"]),
        ]);
        assert_eq!(def.check(), Vec::new());
    }

    #[test]
    fn a_cycle_is_its_own_class() {
        let def = job(vec![
            sql("a", &["c"]),
            sql("b", &["a"]),
            sql("c", &["b"]),
            sql("d", &[]),
        ]);
        let problems = def.check();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems.iter().all(|p| p.cycle));
    }

    #[test]
    fn a_task_that_follows_itself_is_a_cycle() {
        let problems = job(vec![sql("a", &["a"])]).check();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems.iter().all(|p| p.cycle));
    }

    #[test]
    fn unknown_upstreams_duplicates_and_bad_keys_each_have_a_pointer() {
        let def = job(vec![sql("a", &["nope"]), sql("a", &[]), sql("Bad", &[])]);
        let pointers: Vec<String> = def.check().into_iter().map(|p| p.pointer).collect();
        assert_eq!(
            pointers,
            ["/tasks/1/key", "/tasks/2/key", "/tasks/0/after/0"]
        );
    }

    #[test]
    fn counts_retries_kinds_and_self_follows_each_have_a_pointer() {
        let pointers = |def: JobDefinition| -> Vec<String> {
            def.check().into_iter().map(|p| p.pointer).collect()
        };
        assert_eq!(pointers(job(vec![])), ["/tasks"]);
        let many = (0..=MAX_TASKS)
            .map(|i| sql(&format!("t{i}"), &[]))
            .collect();
        assert_eq!(pointers(job(many)), ["/tasks"]);

        let mut pausing = job(vec![sql("a", &[])]);
        pausing.pause_after_failures = Some(MAX_PAUSE_AFTER_FAILURES);
        assert!(pointers(pausing.clone()).is_empty());
        pausing.pause_after_failures = Some(MAX_PAUSE_AFTER_FAILURES + 1);
        assert_eq!(pointers(pausing), ["/pause_after_failures"]);

        let mut bounds = sql("a", &[]);
        bounds.timeout_seconds = Some(0);
        let mut unbounded = job(vec![bounds]);
        unbounded.timeout_seconds = Some(0);
        unbounded.compute = String::from("shared:");
        unbounded.triggers = vec![
            TriggerDefinition::Cron {
                expression: String::from("0 * * * *"),
                time_zone: String::from("UTC"),
                overlap: OverlapPolicy::Skip,
            };
            MAX_TRIGGERS + 1
        ];
        assert_eq!(
            unbounded
                .check()
                .into_iter()
                .map(|p| p.pointer)
                .collect::<Vec<_>>(),
            [
                "/triggers",
                "/timeout_seconds",
                "/compute",
                "/tasks/0/timeout_seconds"
            ]
        );

        let mut retries = sql("a", &[]);
        retries.retries = MAX_RETRIES + 1;
        let mut sql_with_file = sql("b", &[]);
        sql_with_file.statements.clear();
        sql_with_file.file = Some(String::from("/Volumes/x.py"));
        let mut python = sql("c", &[]);
        python.kind = TaskKind::Python;
        assert_eq!(
            pointers(job(vec![retries, sql_with_file, python, sql("d", &["d"])])),
            [
                "/tasks/0/retries",
                "/tasks/1/statements",
                "/tasks/1/file",
                "/tasks/2/statements",
                "/tasks/2/file",
                "/tasks/3/after/0",
            ]
        );
    }

    #[test]
    fn a_python_task_needs_a_file_in_a_volume() {
        let python = |file: &str| {
            let mut task = sql("a", &[]);
            task.kind = TaskKind::Python;
            task.statements.clear();
            task.file = Some(String::from(file));
            job(vec![task])
                .check()
                .into_iter()
                .map(|p| p.pointer)
                .collect::<Vec<_>>()
        };
        for file in ["/Volumes/c/s/v/etl.py", "vol://c.s.v/etl.py"] {
            assert!(python(file).is_empty(), "{file}");
        }
        for file in [
            "",
            "etl.py",
            "/Repos/me/etl.py",
            "s3://bucket/etl.py",
            "vol://main",
            "vol://c.s/etl.py",
            "vol://c..v/etl.py",
            "vol://c.s.v.w/etl.py",
            "vol://c.s.v",
            "/Volumes/c/s/etl.py",
            "/Volumes/c//v/etl.py",
            "/Volumes/c/s/v/",
        ] {
            assert_eq!(python(file), ["/tasks/0/file"], "{file}");
        }
    }

    #[test]
    fn a_container_task_needs_an_image_by_digest_and_a_command() {
        let digest = format!("sha256:{}", "a1".repeat(32));
        let container = |image: Option<String>, command: &[&str]| {
            let mut task = sql("a", &[]);
            task.kind = TaskKind::Container;
            task.statements.clear();
            task.image = image;
            task.command = command.iter().map(|c| String::from(*c)).collect();
            job(vec![task])
                .check()
                .into_iter()
                .map(|p| p.pointer)
                .collect::<Vec<_>>()
        };
        let pinned = format!("registry.example/tool:1.0@{digest}");
        assert!(container(Some(pinned.clone()), &["run", ""]).is_empty());
        for image in [
            String::from("registry.example/tool:1.0"),
            format!("@{digest}"),
            format!("a tool@{digest}"),
            format!("tool@sha256:{}", "A1".repeat(32)),
            format!("tool@sha256:{}", "a".repeat(63)),
            format!("tool@{digest}@{digest}"),
        ] {
            assert_eq!(
                container(Some(image.clone()), &["run"]),
                ["/tasks/0/image"],
                "{image}"
            );
        }
        assert_eq!(container(None, &["run"]), ["/tasks/0/image"]);
        for command in [&[][..], &[""], &["run", "a\0b"]] {
            assert_eq!(
                container(Some(pinned.clone()), command),
                ["/tasks/0/command"]
            );
        }

        let mut other = sql("a", &[]);
        other.image = Some(pinned);
        other.command = vec![String::from("run")];
        let problems = job(vec![other]).check();
        assert_eq!(
            problems.into_iter().map(|p| p.pointer).collect::<Vec<_>>(),
            ["/tasks/0/image", "/tasks/0/command"]
        );
    }

    #[test]
    fn an_image_name_is_a_reference() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let ok = |name: &str| pinned_image(&format!("{name}@{digest}")).is_some();
        for name in [
            "busybox",
            "library/busybox:1.36",
            "registry.example/a/b_c__d-e:V1.0",
            "localhost:5000/tool",
        ] {
            assert!(ok(name), "{name}");
        }
        for name in [
            "",
            "busybox/json?q=",
            "a/../b",
            "--flag",
            "UPPER/Case",
            "a#b",
            "a:",
            "a//b",
            "host.example:x/a",
            &"a".repeat(256),
        ] {
            assert!(!ok(name), "{name}");
        }
    }

    #[test]
    fn a_task_reads_and_unknown_fields_are_refused() {
        let good =
            r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"], "retries": 2}]}"#;
        assert!(serde_json::from_str::<JobDefinition>(good).is_ok_and(|d| d.check().is_empty()));
        let text =
            r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"], "retires": 2}]}"#;
        assert!(serde_json::from_str::<JobDefinition>(text).is_err());
    }

    #[test]
    fn a_bad_schedule_has_a_pointer_to_its_field() -> Result<(), serde_json::Error> {
        let cron = |expression: &str, time_zone: &str| TriggerDefinition::Cron {
            expression: expression.to_owned(),
            time_zone: time_zone.to_owned(),
            overlap: OverlapPolicy::Skip,
        };
        let text = r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"]}]}"#;
        let mut def: JobDefinition = serde_json::from_str(text)?;
        def.triggers = vec![
            cron("0 2 * * *", "Europe/Berlin"),
            cron("0 25 * * *", "UTC"),
            cron("0 2 * * *", "Mars/Olympus"),
            cron("0 0 30 2 *", "UTC"),
        ];
        let problems: Vec<_> = def
            .check()
            .into_iter()
            .map(|p| (p.pointer, p.message))
            .collect();
        let want = [
            (
                "/triggers/1/expression",
                "field 2 of the cron expression is not valid: out of range",
            ),
            ("/triggers/2/time_zone", "unknown time zone"),
            (
                "/triggers/3/expression",
                "no date matches the cron expression, so it would never fire",
            ),
        ];
        assert_eq!(problems, want.map(|(p, m)| (p.to_owned(), m.to_owned())));
        Ok(())
    }

    #[test]
    fn a_job_finished_trigger_reads_with_its_default_and_refuses_what_no_run_ends_in()
    -> Result<(), serde_json::Error> {
        let def: JobDefinition = serde_json::from_str(
            r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"]}], "triggers": [
            {"kind": "job_finished", "job": "nightly"},
            {"kind": "job_finished", "job": " ", "states": []},
            {"kind": "job_finished", "job": "x", "states": ["failed", "running", "skipped"]}]}"#,
        )?;
        assert_eq!(
            def.triggers[0],
            TriggerDefinition::JobFinished {
                job: String::from("nightly"),
                states: vec![RunState::Succeeded],
            }
        );
        assert_eq!(def.triggers[0].kind(), "job_finished");
        let found: Vec<_> = def.check().into_iter().map(|p| p.pointer).collect();
        assert_eq!(
            found,
            [
                "/triggers/1/job",
                "/triggers/1/states",
                "/triggers/2/states/1",
                "/triggers/2/states/2",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_file_trigger_reads_with_its_default_and_refuses_an_outside_location()
    -> Result<(), serde_json::Error> {
        let def: JobDefinition = serde_json::from_str(
            r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"]}], "triggers": [
            {"kind": "file_arrived", "path": "/Volumes/main/shop/in"},
            {"kind": "file_arrived", "path": "s3://bucket/in", "glob": "", "min_interval_seconds": 59},
            {"kind": "file_arrived", "path": "vol://main.shop.in", "min_interval_seconds": 86401}]}"#,
        )?;
        assert_eq!(def.triggers[0].kind(), "file_arrived");
        assert!(matches!(
            def.triggers[0],
            TriggerDefinition::FileArrived {
                glob: None,
                min_interval_seconds: 60,
                ..
            }
        ));
        let found: Vec<_> = def.check().into_iter().map(|p| p.pointer).collect();
        assert_eq!(
            found,
            [
                "/triggers/1/path",
                "/triggers/1/glob",
                "/triggers/1/min_interval_seconds",
                "/triggers/2/min_interval_seconds",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_cron_trigger_reads_with_its_defaults() -> Result<(), serde_json::Error> {
        let text = r#"{"tasks": [{"key": "a", "kind": "sql", "statements": ["SELECT 1"]}],
            "triggers": [{"kind": "cron", "expression": "0 2 * * *", "time_zone": "Europe/Berlin"}]}"#;
        let def: JobDefinition = serde_json::from_str(text)?;
        assert_eq!(def.compute, "auto");
        assert_eq!(
            def.triggers,
            [TriggerDefinition::Cron {
                expression: String::from("0 2 * * *"),
                time_zone: String::from("Europe/Berlin"),
                overlap: OverlapPolicy::Skip,
            }]
        );
        Ok(())
    }
}
