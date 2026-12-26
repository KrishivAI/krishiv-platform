// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The definition of a pipeline's copy.
//!
//! A copy builds some of the pipeline's datasets in schemas of its own and reads the rest from production. The engine
//! knows no copies: the platform changes the registered definition, which is the graph after the project's Python code
//! ran, and never the source files. The names of the datasets that the copy builds become the copy's names, where they
//! are written and where they are read; every other table keeps production's, written in full.
//!
//! What cannot be changed with certainty is refused, with the reason. Code inside a Python function stays as it is:
//! [`CopyDataset::has_code`] says where the platform could not look.

mod names;
mod plan;
mod shape;
mod text;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub use names::TableName;
pub use text::{Defines, NoParser, Parsed, SqlParser, Statement, TextRead, TextReads};

use names::{Meaning, Names, parts};
use plan::Walk;
use text::Edit;
use wire::{Field, Value, fields, message, put_bytes};

/// The seed of a sample: the same data gives the same rows.
const SAMPLE_SEED: i32 = 42;

/// The stack for [`plan::MAX_DEPTH`] messages in each other. Only the part that a plan needs is ever touched.
const STACK_BYTES: usize = 64 << 20;

/// Why a definition cannot be copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Production's name of the dataset; `None` where the reason holds for the whole definition.
    pub dataset: Option<TableName>,
    /// The reason, for a person. It goes on after the dataset's name.
    pub reason: String,
}

impl Refusal {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            dataset: None,
            reason: reason.into(),
        }
    }
}

/// What to copy.
#[derive(Debug, Clone)]
pub struct Ask {
    /// The catalog that the pipeline's names mean where they give none.
    pub catalog: String,
    /// The schema that the pipeline's names mean where they give none.
    pub schema: String,
    /// The datasets that the copy builds: production's name and the copy's. Both end in the same table name.
    pub datasets: Vec<(TableName, TableName)>,
    /// The part of the rows to read from each table of production, above 0 and below 1. `None` reads them all.
    pub sample: Option<f64>,
    /// Whether datasets may be copied that run code the platform cannot look into. That code may read or write
    /// production, so without this they are refused.
    pub allow_code: bool,
}

/// Where a copy reads a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// The copy's own table.
    Copy,
    /// Production's table.
    Production,
}

/// A table that a dataset of a copy reads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Input {
    /// Its name where it is read.
    pub table: TableName,
    /// Whose table that is.
    pub source: Source,
}

/// A dataset of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyDataset {
    /// Production's name.
    pub production: TableName,
    /// The copy's name.
    pub copy: TableName,
    /// What it reads, also through temporary views.
    pub inputs: BTreeSet<Input>,
    /// Whether it runs functions whose code the platform cannot look into.
    /// A function that somebody registered and that SQL text calls by its name is not seen here.
    pub has_code: bool,
}

/// The definition of a copy.
#[derive(Clone, PartialEq, Eq)]
pub struct Copied {
    /// The `PipelineCommand` messages that define it, in order. They carry no graph id: who registers them adds it.
    /// They hold the author's code and literals, so they go to the engine and nowhere else: `Debug` leaves them out.
    pub commands: Vec<Vec<u8>>,
    /// Its datasets, in the order of [`Ask::datasets`].
    pub datasets: Vec<CopyDataset>,
    /// The sinks that are left out: a copy sends nothing out.
    pub sinks: Vec<String>,
}

impl fmt::Debug for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Copied")
            .field("commands", &self.commands.len())
            .field("datasets", &self.datasets)
            .field("sinks", &self.sinks)
            .finish()
    }
}

/// What a flow writes to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    /// A temporary view, by its name in lower case.
    View(String),
    /// A table, by its key.
    Table(TableName),
    Sink,
}

/// One command of the definition.
enum Command<'a> {
    Create(&'a [u8]),
    Output(Vec<Field<'a>>, Target),
    Flow(Vec<Field<'a>>, Target),
    Script {
        fields: Vec<Field<'a>>,
        text: &'a str,
        statements: Vec<Statement>,
        /// The target of each statement that has one.
        targets: Vec<Option<Target>>,
    },
}

/// A flow or a statement after the change.
struct Piece {
    /// The command's number, and the statement's in its script.
    place: (usize, usize),
    change: Change,
    meanings: Vec<Meaning>,
    has_code: bool,
}

enum Change {
    Flow(Vec<u8>),
    Statement(Vec<Edit>),
}

/// The definition of a copy, from the `PipelineCommand` messages of the pipeline's registered graph.
///
/// It blocks the caller until it is done, so async code calls it in `spawn_blocking`. The work grows with the size of
/// the messages times their depth: the caller limits the size.
///
/// # Errors
/// Every dataset that cannot be copied, with the reason, or the reason why nothing can.
pub fn copy(
    commands: &[Vec<u8>],
    ask: &Ask,
    parser: &dyn SqlParser,
) -> Result<Copied, Vec<Refusal>> {
    // A plan is changed by recursion, and one that the engine accepts can be deeper than a server thread's stack.
    std::thread::scope(|scope| {
        let changed = std::thread::Builder::new()
            .name("pipeline-copy".to_owned())
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || changed(commands, ask, parser))
            .map_err(|_| vec![Refusal::new("the server has no thread free to read it")])?;
        changed
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn changed(
    commands: &[Vec<u8>],
    ask: &Ask,
    parser: &dyn SqlParser,
) -> Result<Copied, Vec<Refusal>> {
    let graph = Graph::read(commands, ask, parser).map_err(|refusal| vec![refusal])?;
    let mut pieces = BTreeMap::new();
    let mut waiting: Vec<Target> = graph
        .names
        .copies
        .keys()
        .cloned()
        .map(Target::Table)
        .collect();
    while let Some(target) = waiting.pop() {
        if pieces.contains_key(&target) {
            continue;
        }
        let found = graph.pieces(&target);
        for meaning in found.iter().flatten().flat_map(|piece| &piece.meanings) {
            if let Meaning::View(name) = meaning {
                waiting.push(Target::View(name.clone()));
            }
        }
        pieces.insert(target, found);
    }

    let mut datasets = Vec::new();
    let mut refused = Vec::new();
    for (production, copy) in &ask.datasets {
        match inputs(&Target::Table(production.key()), &pieces) {
            Ok((_, true)) if !ask.allow_code => refused.push(Refusal {
                dataset: Some(production.clone()),
                reason: "it runs code that the platform cannot look into, which may read or write production"
                    .to_owned(),
            }),
            Ok((inputs, has_code)) => datasets.push(CopyDataset {
                production: production.clone(),
                copy: copy.clone(),
                inputs,
                has_code,
            }),
            Err(refusal) => refused.push(Refusal {
                dataset: Some(production.clone()),
                ..refusal
            }),
        }
    }
    if !refused.is_empty() {
        return Err(refused);
    }
    let commands = graph.write(&pieces).map_err(|refusal| vec![refusal])?;
    Ok(Copied {
        commands,
        datasets,
        sinks: graph.sinks,
    })
}

type Pieces = BTreeMap<Target, Result<Vec<Piece>, Refusal>>;

/// What `target` reads, through its temporary views, and whether code runs on the way.
fn inputs(target: &Target, pieces: &Pieces) -> Result<(BTreeSet<Input>, bool), Refusal> {
    let mut found = BTreeSet::new();
    let mut has_code = false;
    let mut seen = BTreeSet::new();
    let mut waiting = vec![target.clone()];
    while let Some(target) = waiting.pop() {
        if !seen.insert(target.clone()) {
            continue;
        }
        let read = match pieces.get(&target) {
            Some(Ok(read)) => read,
            Some(Err(refusal)) => {
                return Err(match &target {
                    Target::View(view) => Refusal::new(format!(
                        "it reads the temporary view {view}, and of that: {}",
                        refusal.reason
                    )),
                    Target::Table(_) | Target::Sink => refusal.clone(),
                });
            }
            None => return Err(Refusal::new("its definition is not complete")),
        };
        for piece in read {
            has_code |= piece.has_code;
            for meaning in &piece.meanings {
                let (table, source) = match meaning {
                    Meaning::View(view) => {
                        waiting.push(Target::View(view.clone()));
                        continue;
                    }
                    Meaning::Copy(copy) => (copy, Source::Copy),
                    Meaning::Production(table) => (table, Source::Production),
                };
                found.insert(Input {
                    table: table.clone(),
                    source,
                });
            }
        }
    }
    Ok((found, has_code))
}

/// A definition as it was read.
struct Graph<'a> {
    commands: Vec<Command<'a>>,
    names: Names,
    sinks: Vec<String>,
    parser: &'a dyn SqlParser,
    fraction: Option<f64>,
}

impl<'a> Graph<'a> {
    fn read(
        commands: &'a [Vec<u8>],
        ask: &Ask,
        parser: &'a dyn SqlParser,
    ) -> Result<Self, Refusal> {
        if ask.sample.is_some_and(|part| !(part > 0.0 && part < 1.0)) {
            return Err(Refusal::new("a sample is a part above 0 and below 1"));
        }
        let mut names = Names {
            catalog: ask.catalog.clone(),
            schema: ask.schema.clone(),
            copies: BTreeMap::new(),
            views: BTreeSet::new(),
            defined: BTreeSet::new(),
        };
        let mut sinks = Vec::new();
        // First the names that the definition gives: a flow may come before what it writes to or reads.
        let mut read = Vec::new();
        let mut created = false;
        for command in commands {
            let body = only(&fields(command)?)?;
            let content = body.bytes()?;
            match body.number {
                1 if created => {
                    return Err(Refusal::new("the definition creates its graph twice"));
                }
                1 => {
                    created = true;
                    names.defaults(content)?;
                }
                2 | 3 | 6 => {}
                _ => {
                    return Err(Refusal::new(
                        "the definition has a command that copies do not know",
                    ));
                }
            }
            let inside = fields(content)?;
            let statements = match body.number {
                6 => {
                    let text = required(&inside, 3)?;
                    text::no_variables(text)?;
                    parser.script(text).map_err(Refusal::new)?
                }
                _ => Vec::new(),
            };
            read.push((body.number, content, inside, statements));
        }
        if names.catalog.is_empty() || names.schema.is_empty() {
            return Err(Refusal::new(
                "the definition has an empty default catalog or schema",
            ));
        }
        let mut sink_names = BTreeSet::new();
        for (number, _, inside, statements) in &read {
            if *number == 2 {
                let name = required(inside, 2)?;
                match single(inside, 3)?.map(|field| field.value) {
                    Some(Value::Number(1 | 2)) => names.define(&parts(name)?)?,
                    Some(Value::Number(3)) => names.define_view(&parts(name)?)?,
                    Some(Value::Number(4)) => {
                        sinks.push(name.to_owned());
                        sink_names.insert(name.to_lowercase());
                    }
                    _ => {
                        return Err(Refusal::new(format!(
                            "{name} is of a kind that copies do not know"
                        )));
                    }
                }
            }
            for statement in statements {
                if let Statement::Definition { defines, parts, .. } = statement {
                    match defines {
                        Defines::Table => names.define(parts)?,
                        Defines::TemporaryView => names.define_view(parts)?,
                        Defines::Flow => {}
                    }
                }
            }
        }
        names.copy(&ask.datasets)?;

        let target = |name: &str| -> Result<Target, Refusal> {
            if sink_names.contains(&name.to_lowercase()) {
                return Ok(Target::Sink);
            }
            names.target(&parts(name)?)
        };
        let commands = read
            .into_iter()
            .map(|(number, content, inside, statements)| {
                Ok(match number {
                    1 => Command::Create(content),
                    2 => {
                        let target = target(required(&inside, 2)?)?;
                        Command::Output(inside, target)
                    }
                    3 => {
                        let target = target(required(&inside, 3)?)?;
                        Command::Flow(inside, target)
                    }
                    _ => {
                        let targets = statements
                            .iter()
                            .map(|statement| script_target(statement, &names))
                            .collect::<Result<_, _>>()?;
                        Command::Script {
                            text: required(&inside, 3)?,
                            fields: inside,
                            statements,
                            targets,
                        }
                    }
                })
            })
            .collect::<Result<_, Refusal>>()?;
        Ok(Self {
            commands,
            names,
            sinks,
            parser,
            fraction: ask.sample,
        })
    }

    /// Every flow into `target`, changed.
    fn pieces(&self, target: &Target) -> Result<Vec<Piece>, Refusal> {
        let mut found = Vec::new();
        for (index, command) in self.commands.iter().enumerate() {
            match command {
                Command::Create(_) => {}
                Command::Output(fields, of) => {
                    if of == target {
                        check_output(fields)?;
                    }
                }
                Command::Flow(fields, of) => {
                    if of == target {
                        let mut walk = Walk::new(&self.names, self.parser, self.fraction);
                        let changed = self.flow(fields, target, &mut walk)?;
                        found.push(Piece {
                            place: (index, 0),
                            change: Change::Flow(changed),
                            meanings: walk.meanings,
                            has_code: walk.has_code,
                        });
                    }
                }
                Command::Script {
                    text,
                    statements,
                    targets,
                    ..
                } => {
                    for (number, (statement, of)) in statements.iter().zip(targets).enumerate() {
                        if of.as_ref() == Some(target) {
                            let (edits, meanings) = self.statement(text, statement, target)?;
                            found.push(Piece {
                                place: (index, number),
                                change: Change::Statement(edits),
                                meanings,
                                has_code: false,
                            });
                        }
                    }
                }
            }
        }
        Ok(found)
    }

    /// The `DefineFlow` message of `fields` for the copy.
    fn flow(
        &self,
        fields: &[Field<'_>],
        target: &Target,
        walk: &mut Walk<'_>,
    ) -> Result<Vec<u8>, Refusal> {
        let copy = self.copy_of(target);
        let mut out = Vec::new();
        let mut has_plan = false;
        for field in fields {
            match (field.number, copy) {
                (1, _) => {}
                // A dataset's own flow has the dataset's name. The name of any other flow names no table.
                (2, Some(copy)) => {
                    let own = self.names.full(&parts(field.text()?)?)?.key();
                    if *target == Target::Table(own) {
                        put_bytes(&mut out, 2, copy.quoted().as_bytes());
                    } else {
                        out.extend_from_slice(field.raw);
                    }
                }
                (3, Some(copy)) => put_bytes(&mut out, 3, copy.quoted().as_bytes()),
                (4, _) => {
                    check_setting(&entry_key(field)?)?;
                    out.extend_from_slice(field.raw);
                }
                (2 | 3 | 5 | 6 | 8, _) => out.extend_from_slice(field.raw),
                (7, _) => {
                    let inside = wire::fields(field.bytes()?)?;
                    let relation = only(&inside)
                        .ok()
                        .filter(|relation| relation.number == 1)
                        .ok_or_else(no_plan)?;
                    has_plan = true;
                    put_bytes(&mut out, 7, &message(1, &walk.relation(relation.bytes()?)?));
                }
                (10, _) => {
                    has_plan = true;
                    put_bytes(&mut out, 10, &walk.auto_cdc(field.bytes()?)?);
                }
                _ => {
                    return Err(Refusal::new(
                        "its flow is of a kind that copies do not know",
                    ));
                }
            }
        }
        if has_plan { Ok(out) } else { Err(no_plan()) }
    }

    fn statement(
        &self,
        text: &str,
        statement: &Statement,
        target: &Target,
    ) -> Result<(Vec<Edit>, Vec<Meaning>), Refusal> {
        let Statement::Definition {
            name,
            properties,
            reads,
            ..
        } = statement
        else {
            return Err(no_plan());
        };
        for property in properties {
            check_property(property)?;
        }
        let (mut edits, meanings) =
            text::edits(text, reads, &BTreeSet::new(), &self.names, self.fraction)?;
        if let Some(copy) = self.copy_of(target) {
            edits.push(Edit {
                span: name.clone(),
                with: copy.quoted(),
            });
        }
        Ok((edits, meanings))
    }

    fn copy_of(&self, target: &Target) -> Option<&TableName> {
        match target {
            Target::Table(key) => self.names.copies.get(key),
            Target::View(_) | Target::Sink => None,
        }
    }

    /// The commands of the copy: only what `pieces` holds.
    fn write(&self, pieces: &Pieces) -> Result<Vec<Vec<u8>>, Refusal> {
        let places: BTreeMap<(usize, usize), &Piece> = pieces
            .values()
            .flatten()
            .flatten()
            .map(|piece| (piece.place, piece))
            .collect();
        let mut out = Vec::new();
        for (index, command) in self.commands.iter().enumerate() {
            match command {
                Command::Create(content) => out.push(message(1, content)),
                Command::Output(fields, target) => {
                    if pieces.contains_key(target) {
                        let copy = self.copy_of(target);
                        out.push(message(2, &output(fields, copy)));
                    }
                }
                Command::Flow(..) => {
                    if let Some(Change::Flow(changed)) =
                        places.get(&(index, 0)).map(|piece| &piece.change)
                    {
                        out.push(message(3, changed));
                    }
                }
                Command::Script {
                    fields,
                    text,
                    statements,
                    ..
                } => {
                    let Some(changed) = self.script(index, text, statements, &places)? else {
                        continue;
                    };
                    let mut script = Vec::new();
                    for field in fields {
                        match field.number {
                            1 => {}
                            3 => put_bytes(&mut script, 3, changed.as_bytes()),
                            _ => script.extend_from_slice(field.raw),
                        }
                    }
                    out.push(message(6, &script));
                }
            }
        }
        Ok(out)
    }

    /// The text of a SQL file for the copy, or `None` where nothing of it is left.
    fn script(
        &self,
        index: usize,
        text: &str,
        statements: &[Statement],
        places: &BTreeMap<(usize, usize), &Piece>,
    ) -> Result<Option<String>, Refusal> {
        let mut edits = Vec::new();
        let mut kept = Vec::new();
        for (number, statement) in statements.iter().enumerate() {
            let Statement::Definition { span, .. } = statement else {
                continue;
            };
            match places.get(&(index, number)) {
                Some(piece) => {
                    if let Change::Statement(own) = &piece.change {
                        edits.extend(own.iter().cloned());
                    }
                    kept.push(*piece);
                }
                None => edits.push(Edit {
                    span: span.clone(),
                    with: String::new(),
                }),
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        let changed = text::apply(text, edits)?;
        // The parser reads the result again: each definition must read what was planned for it, under its new name.
        let unlike = || Refusal::new("a SQL file does not read as planned after the change");
        let again = self.parser.script(&changed).map_err(|_| unlike())?;
        let mut definitions = again.iter().filter_map(|statement| match statement {
            Statement::Definition { parts, reads, .. } => Some((parts, reads)),
            Statement::Set { .. } | Statement::Other(_) => None,
        });
        for piece in kept {
            let (parts, reads) = definitions.next().ok_or_else(unlike)?;
            text::check(reads, &BTreeSet::new(), &piece.meanings)?;
            let is_copy = self
                .names
                .copies
                .values()
                .any(|copy| *parts == copy.parts());
            let is_view = matches!(self.names.target(parts)?, Target::View(_));
            if !is_copy && !is_view {
                return Err(unlike());
            }
        }
        if definitions.next().is_some() {
            return Err(unlike());
        }
        Ok(Some(changed))
    }
}

fn script_target(statement: &Statement, names: &Names) -> Result<Option<Target>, Refusal> {
    match statement {
        Statement::Definition { parts, .. } => names.target(parts).map(Some),
        Statement::Set { key } => check_setting(key).map(|()| None),
        Statement::Other(word) => {
            // Only a keyword: what follows it may hold a secret.
            let keyword: String = word
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .take(20)
                .collect();
            Err(Refusal::new(format!(
                "a SQL file of the pipeline has a statement that copies do not know: {keyword}"
            )))
        }
    }
}

/// The `DefineOutput` message of `fields`, under the copy's name if it has one.
fn output(fields: &[Field<'_>], copy: Option<&TableName>) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        match (field.number, copy) {
            (1, _) => {}
            (2, Some(copy)) => put_bytes(&mut out, 2, copy.quoted().as_bytes()),
            _ => out.extend_from_slice(field.raw),
        }
    }
    out
}

fn check_output(output: &[Field<'_>]) -> Result<(), Refusal> {
    for field in output {
        match field.number {
            1..=5 => {}
            6 => {
                for detail in fields(field.bytes()?)? {
                    match detail.number {
                        1 => check_property(&entry_key(&detail)?)?,
                        2..=6 => {}
                        _ => return Err(unknown_output()),
                    }
                }
            }
            _ => return Err(unknown_output()),
        }
    }
    Ok(())
}

fn unknown_output() -> Refusal {
    Refusal::new("its table has details that copies do not know")
}

fn no_plan() -> Refusal {
    Refusal::new("a flow of it was registered without a plan, so its tables are not known")
}

/// A table at a fixed place would write over production's files.
fn check_property(key: &str) -> Result<(), Refusal> {
    let last = key.rsplit('.').next().unwrap_or(key).to_ascii_lowercase();
    if last == "path" || last == "location" {
        return Err(Refusal::new(format!(
            "its table property {key} sets where its files are, which production's table uses"
        )));
    }
    Ok(())
}

/// The starts of the settings that the engine or its storage reads. Any other key is the author's own.
const ENGINE_SETTINGS: [&str; 4] = ["spark.", "krishiv.", "hive.", "fs."];

/// The engine's settings that change neither what a name means nor where files are, in lower case.
const HARMLESS_SETTINGS: [&str; 9] = [
    "spark.sql.ansi.enabled",
    "spark.sql.autobroadcastjointhreshold",
    "spark.sql.files.maxpartitionbytes",
    "spark.sql.legacy.timeparserpolicy",
    "spark.sql.mapkeydeduppolicy",
    "spark.sql.session.timezone",
    "spark.sql.shuffle.partitions",
    "spark.sql.storeassignmentpolicy",
    "spark.sql.timestamptype",
];

/// Refuses each setting of the engine that is not known to be harmless: some change what a name means
/// (`spark.sql.defaultCatalog`, `spark.sql.caseSensitive`), others where files are (`spark.sql.warehouse.dir`,
/// `spark.sql.streaming.checkpointLocation`).
fn check_setting(key: &str) -> Result<(), Refusal> {
    let lower = key.trim().to_ascii_lowercase();
    let of_the_engine = ENGINE_SETTINGS.iter().any(|start| lower.starts_with(start));
    let harmless =
        HARMLESS_SETTINGS.contains(&lower.as_str()) || lower.starts_with("spark.sql.adaptive.");
    if of_the_engine && !harmless {
        return Err(Refusal::new(format!(
            "the setting {key} may change which tables or files it uses"
        )));
    }
    Ok(())
}

/// The key of an entry of a map from strings.
fn entry_key(field: &Field<'_>) -> Result<String, Refusal> {
    let entry = fields(field.bytes()?)?;
    Ok(single(&entry, 1)?
        .map(|key| key.text())
        .transpose()?
        .unwrap_or_default()
        .to_owned())
}

/// The only field of a message.
fn only<'a>(fields: &[Field<'a>]) -> Result<Field<'a>, Refusal> {
    match fields {
        [field] => Ok(*field),
        _ => Err(Refusal::new("its registered plan is not a valid message")),
    }
}

/// Field `number`, which may be there once. A second one would leave it open which of them counts.
fn single<'a>(fields: &[Field<'a>], number: u32) -> Result<Option<Field<'a>>, Refusal> {
    let mut found = fields.iter().filter(|field| field.number == number);
    let first = found.next().copied();
    if found.next().is_some() {
        return Err(Refusal::new("its registered plan gives a value twice"));
    }
    Ok(first)
}

/// The text of field `number`, which must be there.
fn required<'a>(fields: &[Field<'a>], number: u32) -> Result<&'a str, Refusal> {
    single(fields, number)?
        .ok_or_else(|| Refusal::new("a command of the definition is not complete"))?
        .text()
}
