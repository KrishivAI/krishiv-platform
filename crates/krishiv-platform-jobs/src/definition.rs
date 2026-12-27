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
use krishiv_platform_loads::definition::IngestDefinition;

/// Most tasks in one job.
pub const MAX_TASKS: usize = 100;
/// Most retries of one task.
pub const MAX_RETRIES: u32 = 10;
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
    /// A `python` task's file in the workspace (a volume or a Git folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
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
            if task.kind == TaskKind::Python {
                problems.push(Problem::at(
                    format!("/tasks/{i}/kind"),
                    "`python` tasks are not run yet",
                ));
            }
            if task.kind == TaskKind::Ingest {
                problems.push(Problem::at(
                    format!("/tasks/{i}/kind"),
                    "`ingest` tasks are not run yet",
                ));
            }
            if let Some(ingest) = &task.ingest {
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
            };
            for (field, given) in [
                ("statements", !task.statements.is_empty()),
                ("file", task.file.is_some()),
                ("expression", task.expression.is_some()),
                ("ingest", task.ingest.is_some()),
                ("job", task.job.is_some()),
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
                    if !path.starts_with("/Volumes/") && !path.starts_with("vol://") {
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
    use super::*;

    fn sql(key: &str, after: &[&str]) -> TaskDefinition {
        TaskDefinition {
            key: String::from(key),
            kind: TaskKind::Sql,
            statements: vec![String::from("SELECT 1")],
            file: None,
            expression: None,
            ingest: None,
            job: None,
            parameters: BTreeMap::new(),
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
    fn an_ingest_task_is_checked_and_not_run_yet() {
        let mut task = sql("load", &[]);
        task.kind = TaskKind::Ingest;
        task.statements.clear();
        task.ingest = serde_json::from_value(serde_json::json!({
            "source": {"connection": "warehouse"},
            "into": "main",
            "streams": [{"table": "public.orders", "mode": "full"}],
        }))
        .ok();
        assert_eq!(
            problem_pointers(job(vec![task])),
            ["/tasks/0/kind", "/tasks/0/ingest/into"]
        );
    }

    #[test]
    fn only_an_ingest_task_has_ingest() {
        let mut task = sql("load", &[]);
        task.kind = TaskKind::Ingest;
        task.statements.clear();
        assert_eq!(
            problem_pointers(job(vec![task])),
            ["/tasks/0/kind", "/tasks/0/ingest"]
        );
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
                "/tasks/2/kind",
                "/tasks/2/statements",
                "/tasks/2/file",
                "/tasks/3/after/0",
            ]
        );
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
