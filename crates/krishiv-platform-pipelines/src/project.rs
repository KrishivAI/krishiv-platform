// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A pipeline's files: what a save checks of them, and the project a pipeline made without files starts with.
//!
//! The project is Spark's own: `spark-pipeline.yml` at the root, and SQL and Python files. A save checks the paths, the
//! sizes and the project file's keys. Whether the files describe a graph is the engine's answer, at a deploy.
//!
//! A problem names the file, the key and, where it is known, the line. It never quotes a value: a value can be a secret.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use serde_json::Value;

use crate::settings::{may_set, refused_set, shown};
use crate::storage::StorageUri;

/// The project file, at the root.
pub const PROJECT_FILE: &str = "spark-pipeline.yml";
/// The most bytes of one version's files together.
pub const MAX_BYTES: usize = 10 * 1024 * 1024;
/// The most files of one version.
pub const MAX_FILES: usize = 1_000;
/// The longest path of a file, in bytes.
const MAX_PATH: usize = 512;

/// Spark's keys of the project file. `schema` is its other word for `database`.
const KEYS: [&str; 7] = [
    "name",
    "storage",
    "catalog",
    "database",
    "schema",
    "configuration",
    "libraries",
];
/// The settings the platform decides on, in lower case. [`may_set`] refuses them too; they have a message of their own.
const OWNED_SETTINGS: [&str; 3] = [
    "krishiv.pipeline.id",
    "krishiv.pipeline.member",
    "krishiv.pipeline.ondefinitionchange",
];

/// The class of a project that is not valid.
pub const DEFINITION_INVALID: &str = "KRISHIV_PIPELINE_DEFINITION_INVALID";
/// The class of a setting that a pipeline may not set.
pub const CONF_NOT_SETTABLE: &str = "KRISHIV_PIPELINE_CONF_NOT_SETTABLE";
/// The class of a project over a limit.
pub const LIMIT_EXCEEDED: &str = "KRISHIV_PIPELINE_LIMIT_EXCEEDED";

/// The files of a version by path.
pub type Files = BTreeMap<String, String>;

/// Checks the paths and sizes of `files` and gives them ordered by path.
///
/// # Errors
/// `KRISHIV_PIPELINE_DEFINITION_INVALID` for a path that is not a plain relative path, or is there twice, or is also a
/// folder of another; `KRISHIV_PIPELINE_LIMIT_EXCEEDED` for too many files or bytes.
pub fn checked_files(files: impl IntoIterator<Item = (String, String)>) -> Result<Files, ApiError> {
    let mut kept = Files::new();
    let mut problems = Vec::new();
    let mut bytes = 0_usize;
    for (at, (path, content)) in files.into_iter().enumerate() {
        if at >= MAX_FILES {
            return Err(over("A pipeline has at most 1,000 files."));
        }
        bytes = bytes.saturating_add(content.len());
        if bytes > MAX_BYTES {
            return Err(over("The files of a pipeline are at most 10 MiB together."));
        }
        let field = format!("files/{at}/path");
        if let Some(problem) = path_problem(&path) {
            problems.push(FieldProblem {
                field,
                problem: problem.to_owned(),
            });
            continue;
        }
        match kept.entry(path) {
            Entry::Vacant(free) => {
                free.insert(content);
            }
            Entry::Occupied(_) => problems.push(FieldProblem {
                field,
                problem: "is the path of another file too".to_owned(),
            }),
        }
    }
    let folders: BTreeSet<&str> = kept
        .keys()
        .flat_map(|path| path.match_indices('/').map(|(at, _)| &path[..at]))
        .collect();
    problems.extend(
        kept.keys()
            .filter(|path| folders.contains(path.as_str()))
            .map(|path| FieldProblem {
                field: path.clone(),
                problem: "is a file and a folder".to_owned(),
            }),
    );
    if problems.is_empty() {
        Ok(kept)
    } else {
        Err(invalid("The paths of the files are not valid.", problems))
    }
}

fn path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() || path.len() > MAX_PATH {
        Some("must have 1 to 512 bytes")
    } else if path.chars().any(|c| c.is_control() || c == '\\') {
        Some("holds a control character or a `\\`")
    } else if path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        Some("must be relative, without a `.`, `..` or empty segment")
    } else if !path
        .rsplit_once('.')
        .is_some_and(|(_, kind)| matches!(kind, "sql" | "py" | "yml" | "yaml"))
    {
        Some("must end in `.sql`, `.py`, `.yml` or `.yaml`")
    } else {
        None
    }
}

/// Checks the project file of `files` and gives its `storage`, or `None` where it names none.
///
/// # Errors
/// `KRISHIV_PIPELINE_DEFINITION_INVALID` for a missing file, a file that is not YAML, or a wrong key or value;
/// `KRISHIV_PIPELINE_CONF_NOT_SETTABLE` for a setting that a pipeline may not set.
pub fn checked_project(files: &Files) -> Result<Option<StorageUri>, ApiError> {
    let (text, project) = parsed(files)?;
    let mut problems = Vec::new();
    let mut say = |key: &str, problem: &str| {
        problems.push(FieldProblem {
            field: format!("{PROJECT_FILE}: {key}"),
            problem: problem.to_owned(),
        });
    };
    for key in project.keys().filter(|key| !KEYS.contains(&key.as_str())) {
        say(key, "is not a key of Spark's project file");
    }
    if !project.contains_key("name") {
        say("name", "is missing");
    }
    for key in ["name", "storage", "catalog", "database", "schema"] {
        match project.get(key) {
            Some(Value::String(text)) if !text.trim().is_empty() => {}
            Some(_) => say(key, "must be a text that is not empty"),
            None => {}
        }
    }
    if project.contains_key("database") && project.contains_key("schema") {
        say("schema", "means the same as `database`: keep one of them");
    }
    let settings = match project.get("configuration") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(settings)) => {
            for (key, value) in settings {
                if matches!(value, Value::Null | Value::Array(_) | Value::Object(_)) {
                    say(&format!("configuration.{key}"), "must be one value");
                }
            }
            settings.keys().map(String::as_str).collect()
        }
        Some(_) => {
            say("configuration", "must be a mapping of settings");
            Vec::new()
        }
    };
    if project.get("libraries").is_some_and(|l| !are_globs(l)) {
        say(
            "libraries",
            "must be a list of `glob` entries, each with an `include`",
        );
    }
    let storage = match project.get("storage") {
        Some(Value::String(text)) if !text.trim().is_empty() => StorageUri::parse(text)
            .map_err(|problem| say("storage", problem.0))
            .ok(),
        _ => None,
    };
    if !problems.is_empty() {
        return Err(invalid("The project file is not valid.", problems));
    }
    if let Some(key) = settings.into_iter().find(|key| !may_set(key)) {
        let line = text.lines().position(|line| line.contains(key));
        let field = format!("{PROJECT_FILE}: configuration.{}", shown(key));
        return Err(not_settable(
            PROJECT_FILE,
            field,
            line.map(|at| at + 1),
            key,
        ));
    }
    Ok(storage)
}

/// The project file's text and its keys.
fn parsed(files: &Files) -> Result<(&str, BTreeMap<String, Value>), ApiError> {
    let text = files.get(PROJECT_FILE).ok_or_else(|| {
        wrong(
            PROJECT_FILE,
            "is missing: the project file is at the root of the files",
        )
    })?;
    // The parser's own budget stays on: it bounds the depth, the nodes and what aliases expand to.
    let options = serde_saphyr::options! { with_snippet: false };
    let project = serde_saphyr::from_str_with_options(text, options).map_err(|e| {
        let problem = match e.location() {
            Some(at) => format!(
                "is not a YAML mapping of keys that are there once (line {})",
                at.line()
            ),
            None => "is not a YAML mapping of keys that are there once".to_owned(),
        };
        wrong(PROJECT_FILE, &problem)
    })?;
    Ok((text, project))
}

/// What a project gives the engine to plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// The catalog of a name without one, where the project names it.
    pub catalog: Option<String>,
    /// The schema of a name without one, where the project names it.
    pub schema: Option<String>,
    /// The settings its flows run with.
    pub settings: BTreeMap<String, String>,
    /// The SQL files `libraries` names, by path.
    pub files: Files,
}

/// The definition in `files`, chosen by `libraries` as Spark's own tool does: an `include` that ends in `/**` is every
/// file under that folder, any other is the one file with that path, and one that matches nothing is no problem.
///
/// A file named twice is defined once.
///
/// # Errors
/// As [`checked_project`], also for a `SET` in a chosen file; and `KRISHIV_PIPELINE_DEFINITION_INVALID` for a chosen
/// file that is not SQL.
pub fn definition(files: &Files) -> Result<Definition, ApiError> {
    checked_project(files)?;
    let (_, project) = parsed(files)?;
    let text = |key: &str| project.get(key).and_then(Value::as_str).map(str::to_owned);
    let settings = project
        .get("configuration")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            (key.clone(), value)
        })
        .collect();
    let includes: Vec<&str> = project
        .get("libraries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.pointer("/glob/include").and_then(Value::as_str))
        .collect();
    let chosen: Files = files
        .iter()
        .filter(|(path, _)| includes.iter().any(|include| includes_path(include, path)))
        .map(|(path, content)| (path.clone(), content.clone()))
        .collect();
    let problems: Vec<FieldProblem> = chosen
        .keys()
        .filter(|path| !path.ends_with(".sql"))
        .map(|path| FieldProblem {
            field: path.clone(),
            problem: if path.ends_with(".py") {
                "is a Python file: a pipeline takes only SQL files yet"
            } else {
                "is not a SQL file, and `libraries` names it"
            }
            .to_owned(),
        })
        .collect();
    if !problems.is_empty() {
        return Err(invalid(
            "The pipeline's definition files must be SQL files.",
            problems,
        ));
    }
    let mut read = 0;
    for (path, text) in &chosen {
        if let Some((line, key)) = refused_set(text, &mut read) {
            return Err(not_settable(path, path.clone(), Some(line), key));
        }
    }
    Ok(Definition {
        catalog: text("catalog"),
        schema: text("database").or_else(|| text("schema")),
        settings,
        files: chosen,
    })
}

fn includes_path(include: &str, path: &str) -> bool {
    if path.split('/').any(|part| part == "__pycache__") {
        return false;
    }
    match include.strip_suffix("/**") {
        Some(folder) => path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/')),
        None => include == path,
    }
}

fn are_globs(libraries: &Value) -> bool {
    libraries.as_array().is_some_and(|entries| {
        entries.iter().all(|entry| {
            entry
                .pointer("/glob/include")
                .and_then(Value::as_str)
                .is_some_and(|include| !include.is_empty())
        })
    })
}

/// The project of a pipeline that is made without files. `name` and `storage` are written as JSON texts, which are
/// YAML texts too.
#[must_use]
pub fn starter(name: &str, storage: &StorageUri) -> Files {
    let project = format!(
        "name: {}\nstorage: {}\nlibraries:\n  - glob:\n      include: transformations/**\n",
        Value::from(name),
        Value::from(storage.as_str()),
    );
    Files::from([(PROJECT_FILE.to_owned(), project)])
}

/// Adds `storage` to a project file that names none, as a last line of its own.
///
/// # Errors
/// `KRISHIV_PIPELINE_DEFINITION_INVALID` where the file's form does not take one more line, as `{name: a}`.
pub fn with_storage(files: &mut Files, storage: &StorageUri) -> Result<(), ApiError> {
    if let Some(text) = files.get_mut(PROJECT_FILE) {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("storage: {}\n", Value::from(storage.as_str())));
    }
    match checked_project(files) {
        Ok(Some(written)) if written == *storage => Ok(()),
        _ => Err(wrong(
            &format!("{PROJECT_FILE}: storage"),
            "is missing, and could not be added: write the file with one key on each line",
        )),
    }
}

/// One problem of a project.
pub(crate) fn wrong(field: &str, problem: &str) -> ApiError {
    invalid(
        &format!("`{field}` {problem}."),
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.to_owned(),
        }],
    )
}

fn invalid(message: &str, problems: Vec<FieldProblem>) -> ApiError {
    ApiError::invalid_fields(message.to_owned(), problems).with_class(DEFINITION_INVALID, None)
}

fn over(message: &'static str) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message)
        .with_class(LIMIT_EXCEEDED, None)
        .with_hint("Take out files that the pipeline does not need, or make two pipelines.")
}

fn not_settable(file: &str, field: String, line: Option<usize>, key: &str) -> ApiError {
    let line = line.map(|at| format!(" (line {at})")).unwrap_or_default();
    let (problem, hint) = if OWNED_SETTINGS.contains(&key.trim().to_ascii_lowercase().as_str()) {
        (
            "is set by the platform",
            "Remove the setting. The platform asks at a deploy what to do with the data of a changed dataset.",
        )
    } else {
        (
            "cannot be set in a pipeline",
            "Remove the setting. The guide to pipelines lists the settings of the engine that a pipeline may use.",
        )
    };
    let key = shown(key);
    ApiError::invalid_fields(
        format!("`{key}` in {file}{line} {problem}."),
        vec![FieldProblem {
            field,
            // The editor shows this text alone.
            problem: format!("`{key}`{line} {problem}"),
        }],
    )
    .with_class(CONF_NOT_SETTABLE, None)
    .with_hint(hint)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]

    use super::*;

    fn project(text: &str) -> Files {
        Files::from([(PROJECT_FILE.to_owned(), text.to_owned())])
    }

    fn storage() -> StorageUri {
        StorageUri::parse("s3://lake/w/_pipelines/1").unwrap()
    }

    #[test]
    fn the_starter_project_is_valid_for_any_name() {
        for name in ["orders", "a: b # c", "\"quoted\"", "yes", "12", "ré-sumé"] {
            let files = starter(name, &storage());
            assert_eq!(checked_project(&files).unwrap(), Some(storage()), "{name}");
        }
    }

    #[test]
    fn a_missing_storage_is_added_as_a_line() {
        for text in [
            "name: a",
            "name: a\n",
            "name: a\nlibraries:\n  - glob: {include: x/**}\n",
        ] {
            let mut files = project(text);
            assert_eq!(checked_project(&files).unwrap(), None);
            with_storage(&mut files, &storage()).unwrap();
            assert!(files[PROJECT_FILE].starts_with(text));
        }
        assert!(with_storage(&mut project("{name: a}"), &storage()).is_err());
    }

    #[test]
    fn a_wrong_project_file_is_refused() {
        for text in [
            "",
            "- a",
            "name: [",
            "name: a\nname: b",
            "storage: s3://l/p",
            "name: 3",
            "name: ''",
            "name: a\ncolour: red",
            "name: a\ndatabase: d\nschema: s",
            "name: a\nstorage: lake/p",
            "name: a\nstorage: s3://lake",
            "name: a\nconfiguration: 3",
            "name: a\nconfiguration: {k: [1]}",
            "name: a\nlibraries: x",
            "name: a\nlibraries: [{file: x.sql}]",
        ] {
            assert!(checked_project(&project(text)).is_err(), "{text:?}");
        }
        assert!(checked_project(&Files::new()).is_err());
    }

    #[test]
    fn a_definition_is_what_libraries_names() {
        let mut files = project(
            "name: a\ncatalog: main\nschema: sales\nconfiguration: {a: true, b: 3, c: x}\nlibraries:\n  \
             - glob: {include: t/**}\n  - glob: {include: one.sql}\n  - glob: {include: t/a.sql}\n  \
             - glob: {include: none.sql}\n",
        );
        for path in ["t/a.sql", "t/u/b.sql", "one.sql", "two.sql", "tt/c.sql"] {
            files.insert(path.to_owned(), path.to_owned());
        }
        let of = definition(&files).unwrap();
        assert_eq!(of.catalog.as_deref(), Some("main"));
        assert_eq!(of.schema.as_deref(), Some("sales"));
        let settings = [("a", "true"), ("b", "3"), ("c", "x")];
        assert_eq!(
            of.settings,
            settings.map(|(k, v)| (k.to_owned(), v.to_owned())).into()
        );
        assert_eq!(
            Vec::from_iter(of.files.keys()),
            ["one.sql", "t/a.sql", "t/u/b.sql"]
        );
    }

    #[test]
    fn a_definition_without_the_optional_keys_leaves_them_open() {
        let of = definition(&project("name: a")).unwrap();
        assert_eq!((of.catalog, of.schema), (None, None));
        assert!(of.settings.is_empty() && of.files.is_empty());
    }

    #[test]
    fn a_chosen_file_that_is_not_sql_is_refused_by_its_path() {
        for path in ["t/a.py", "t/a.yml"] {
            let mut files = project("name: a\nlibraries: [{glob: {include: t/**}}]");
            files.insert(path.to_owned(), String::new());
            let error = definition(&files).unwrap_err();
            assert!(format!("{error:?}").contains(path), "{path}");
            files = project("name: a\nlibraries: [{glob: {include: other/**}}]");
            files.insert(path.to_owned(), String::new());
            assert!(definition(&files).is_ok(), "{path}");
        }
    }

    #[test]
    fn a_problem_never_quotes_a_value() {
        for text in [
            "name: a\npassword: hunter2",
            "name: a\nconfiguration: hunter2",
            "name: a\nstorage: hunter2",
            "name: a\nname: hunter2",
            "hunter2",
        ] {
            let error = checked_project(&project(text)).unwrap_err();
            assert!(!format!("{error:?}").contains("hunter2"), "{text:?}");
        }
    }

    #[test]
    fn a_setting_of_the_platform_is_refused_with_its_line() {
        let text = "name: a\nconfiguration:\n  krishiv.pipeline.onDefinitionChange: rebuild\n";
        let error = checked_project(&project(text)).unwrap_err();
        assert!(format!("{error:?}").contains("(line 3)"));
        assert!(format!("{error:?}").contains(CONF_NOT_SETTABLE));
    }

    #[test]
    fn a_pipeline_sets_only_harmless_settings_of_the_engine() {
        let of = |setting: &str, sql: &str| {
            let mut files = project(&format!(
                "name: a\nconfiguration:\n  {setting}: 1\nlibraries: [{{glob: {{include: a.sql}}}}]"
            ));
            files.insert("a.sql".to_owned(), sql.to_owned());
            files
        };
        for setting in ["spark.sql.shuffle.partitions", "my.own"] {
            let files = of(setting, "SET spark.sql.ansi.enabled = true;");
            assert!(checked_project(&files).is_ok(), "{setting}");
            assert_eq!(definition(&files).unwrap().settings[setting], "1");
        }
        for setting in [
            "spark.sql.variable.substitute",
            "Spark.SQL.Variable.Substitute",
            "krishiv.catalog.main.uri",
        ] {
            let files = of(setting, "");
            // At a save, and before the engine is asked: a project from before this list may hold any setting.
            for refused in [
                checked_project(&files).unwrap_err(),
                definition(&files).unwrap_err(),
            ] {
                let error = format!("{refused:?}");
                assert!(error.contains(CONF_NOT_SETTABLE), "{error}");
                assert!(error.contains(setting), "{error}");
                let problem = format!("`{setting}` (line 3) cannot be set in a pipeline");
                assert!(error.contains(&problem), "{error}");
            }
        }
        let mut files = of("my.own", "\nSET spark.sql.variable.substitute = true;");
        let error = format!("{:?}", definition(&files).unwrap_err());
        assert!(error.contains(CONF_NOT_SETTABLE), "{error}");
        assert!(error.contains("a.sql (line 2)"), "{error}");
        let problem = "`spark.sql.variable.substitute` (line 2) cannot be set in a pipeline";
        assert!(error.contains(problem), "{error}");
        // A file that is not part of the pipeline does not count.
        let text = files.remove("a.sql").unwrap();
        files.insert("b.sql".to_owned(), text);
        assert!(definition(&files).is_ok());
    }

    #[test]
    fn the_sql_files_of_a_pipeline_share_the_limit_of_reading() {
        let mut files =
            project("name: a\nlibraries: [{glob: {include: a.sql}}, {glob: {include: b.sql}}]");
        files.insert("a.sql".to_owned(), "set/*".repeat(3_000));
        files.insert("b.sql".to_owned(), String::new());
        assert!(definition(&files).is_ok());
        files.insert("b.sql".to_owned(), "set/*".repeat(3_000));
        let error = format!("{:?}", definition(&files).unwrap_err());
        assert!(error.contains("`SET` in b.sql"), "{error}");
    }

    #[test]
    fn a_path_must_be_plain_and_there_once() {
        let check = |paths: &[&str]| {
            checked_files(paths.iter().map(|p| ((*p).to_owned(), String::new()))).is_ok()
        };
        assert!(check(&["a.sql", "b/c.py"]));
        for paths in [
            &[""][..],
            &["/a.sql"],
            &["a/"],
            &["a//b.sql"],
            &["../a.sql"],
            &["a/./b.sql"],
            &["a\\b.sql"],
            &["a\nb.sql"],
            &["a"],
            &["a.txt"],
            &["a.sql", "a.sql"],
            &["a.sql", "a.sql/b.sql"],
        ] {
            assert!(!check(paths), "{paths:?}");
        }
    }

    #[test]
    fn the_limits_hold() {
        let of = |n: usize, size: usize| {
            checked_files((0..n).map(|i| (format!("f{i}.sql"), "x".repeat(size))))
        };
        assert!(of(MAX_FILES, 1).is_ok());
        assert!(of(MAX_FILES + 1, 1).is_err());
        assert!(of(1, MAX_BYTES).is_ok());
        assert!(of(2, MAX_BYTES / 2 + 1).is_err());
    }
}
