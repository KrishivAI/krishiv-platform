// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The plan of a flow, changed relation by relation.

use std::collections::{BTreeMap, BTreeSet};

use super::names::{Meaning, Names, TableName, parts};
use super::shape::{Holds, Kind, reads_no_table, relation_name};
use super::text::{self, Parsed, SqlParser};
use super::wire::{Field, fields, message, put_bytes, put_double, put_number};
use super::{Refusal, SAMPLE_SEED, only, required, single};

/// How deep messages may lie in each other: the engine's own limit, so a plan that runs can be copied. A loop of
/// `withColumn` calls nests two messages per call.
pub(super) const MAX_DEPTH: usize = 1024;

/// One walk through a flow's plan.
pub(super) struct Walk<'a> {
    names: &'a Names,
    parser: &'a dyn SqlParser,
    fraction: Option<f64>,
    depth: usize,
    /// What each read means.
    pub(super) meanings: Vec<Meaning>,
    /// Whether the plan runs code that cannot be looked into.
    pub(super) has_code: bool,
}

impl<'a> Walk<'a> {
    pub(super) fn new(names: &'a Names, parser: &'a dyn SqlParser, fraction: Option<f64>) -> Self {
        Self {
            names,
            parser,
            fraction,
            depth: 0,
            meanings: Vec::new(),
            has_code: false,
        }
    }

    /// A `Relation` for the copy.
    pub(super) fn relation(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        self.relation_with(bytes, &BTreeSet::new())
    }

    /// `local` are the names that data frames have in the SQL text of this relation.
    fn relation_with(
        &mut self,
        bytes: &[u8],
        local: &BTreeSet<String>,
    ) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        let (common, body): (Vec<Field<'_>>, Vec<Field<'_>>) =
            all.into_iter().partition(|field| field.number == 1);
        let body = only(&body)?;
        let Some(holds) = Kind::Relation.field(body.number) else {
            return Err(Refusal::new(match relation_name(body.number) {
                Some(name) => format!("it reads {name}"),
                None => format!(
                    "its plan has a relation that copies do not know (number {})",
                    body.number
                ),
            }));
        };
        let mut out = Vec::new();
        for field in common {
            out.extend_from_slice(field.raw);
        }
        let mut sampled = None;
        match holds {
            Holds::Message(Kind::Read) => {
                let (read, from_production) = self.read(body.bytes()?)?;
                put_bytes(&mut out, body.number, &read);
                sampled = self.fraction.filter(|_| from_production);
            }
            Holds::Message(Kind::Sql) => {
                let sql = self.nested(|walk| walk.sql(body.bytes()?, local))?;
                put_bytes(&mut out, body.number, &sql);
            }
            _ => self.field(&body, holds, &mut out)?,
        }
        Ok(match sampled {
            Some(fraction) => sample(&out, fraction),
            None => out,
        })
    }

    fn field(&mut self, field: &Field<'_>, holds: Holds, out: &mut Vec<u8>) -> Result<(), Refusal> {
        match holds {
            Holds::Plain => out.extend_from_slice(field.raw),
            Holds::Code => {
                self.has_code = true;
                out.extend_from_slice(field.raw);
            }
            Holds::Message(kind) => {
                let bytes = field.bytes()?;
                let changed = self.nested(|walk| walk.message(kind, bytes))?;
                put_bytes(out, field.number, &changed);
            }
        }
        Ok(())
    }

    fn nested<T>(
        &mut self,
        inside: impl FnOnce(&mut Self) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        if self.depth == MAX_DEPTH {
            return Err(Refusal::new("its plan is nested too deeply"));
        }
        self.depth += 1;
        let result = inside(self);
        self.depth -= 1;
        result
    }

    fn message(&mut self, kind: Kind, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        match kind {
            Kind::Relation => return self.relation(bytes),
            Kind::Read => return self.read(bytes).map(|(read, _)| read),
            Kind::RelationChanges => return self.changes(bytes),
            Kind::Sql => return self.sql(bytes, &BTreeSet::new()),
            Kind::WithRelations => return self.with_relations(bytes),
            Kind::ExpressionString => return self.expression_string(bytes),
            Kind::TableFunction => {
                let function = required(&fields(bytes)?, 1)?.to_owned();
                if !reads_no_table(&function) {
                    return Err(Refusal::new(format!(
                        "it reads from the table function {function}"
                    )));
                }
            }
            Kind::Expression | Kind::NamedExpression | Kind::Fields(_) => {}
        }
        let mut out = Vec::with_capacity(bytes.len());
        for field in fields(bytes)? {
            let holds = kind.field(field.number).ok_or_else(|| unknown(&field))?;
            self.field(&field, holds, &mut out)?;
        }
        Ok(out)
    }

    /// The table that a written name means in the copy, or `None` for a temporary view, whose name stays.
    fn table(&mut self, name: &str) -> Result<Option<TableName>, Refusal> {
        let meaning = self.names.meaning(&parts(name)?)?;
        let table = match &meaning {
            Meaning::View(_) => None,
            Meaning::Copy(table) | Meaning::Production(table) => Some(table.clone()),
        };
        self.meanings.push(meaning);
        Ok(table)
    }

    fn last_is_production(&self) -> bool {
        matches!(self.meanings.last(), Some(Meaning::Production(_)))
    }

    /// A `Read`, and whether it reads a table of production.
    fn read(&mut self, bytes: &[u8]) -> Result<(Vec<u8>, bool), Refusal> {
        let all = fields(bytes)?;
        let mut out = Vec::new();
        let mut from_production = false;
        let Some(named) = single(&all, 1)? else {
            return Err(Refusal::new(
                "it reads files or another source directly, not a table",
            ));
        };
        for field in &all {
            match field.number {
                1 => {
                    put_bytes(&mut out, 1, &self.named(named.bytes()?, 2)?);
                    from_production = self.last_is_production();
                }
                3 => out.extend_from_slice(field.raw),
                _ => return Err(unknown(field)),
            }
        }
        Ok((out, from_production))
    }

    /// A message with a table's name in field 1 and only plain fields up to `last`.
    fn named(&mut self, bytes: &[u8], last: u32) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        let table = self.table(required(&all, 1)?)?;
        let mut out = Vec::new();
        for field in &all {
            match (field.number, &table) {
                (1, Some(table)) => put_bytes(&mut out, 1, table.quoted().as_bytes()),
                (number, _) if number <= last => out.extend_from_slice(field.raw),
                _ => return Err(unknown(field)),
            }
        }
        Ok(out)
    }

    fn changes(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let changed = self.named(bytes, 3)?;
        self.no_sample_of_changes()?;
        Ok(changed)
    }

    /// A part of the changes would delete rows that were never there.
    fn no_sample_of_changes(&self) -> Result<(), Refusal> {
        if self.fraction.is_some() && self.last_is_production() {
            return Err(Refusal::new(
                "it reads the changes of a table, which cannot be sampled",
            ));
        }
        Ok(())
    }

    /// An `AutoCdcFlowDetails`.
    pub(super) fn auto_cdc(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        let source = self.table(required(&all, 1)?)?;
        self.no_sample_of_changes()?;
        let mut out = Vec::new();
        for field in &all {
            match (field.number, &source) {
                (1, Some(table)) => put_bytes(&mut out, 1, table.quoted().as_bytes()),
                (1 | 10, _) => out.extend_from_slice(field.raw),
                (2 | 3 | 6..=9 | 11 | 12 | 14 | 15, _) => {
                    self.field(field, Holds::Message(Kind::Expression), &mut out)?;
                }
                _ => return Err(unknown(field)),
            }
        }
        Ok(out)
    }

    fn with_relations(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        // A data frame that a SQL text names is a reference with an alias.
        let mut local = BTreeSet::new();
        for reference in all.iter().filter(|field| field.number == 2) {
            for body in fields(reference.bytes()?)? {
                if body.number == 16 {
                    local.insert(required(&fields(body.bytes()?)?, 2)?.to_lowercase());
                }
            }
        }
        let mut out = Vec::new();
        for field in &all {
            let content = field.bytes()?;
            let changed = match field.number {
                1 => self.nested(|walk| walk.relation_with(content, &local))?,
                2 => self.nested(|walk| walk.relation(content))?,
                _ => return Err(unknown(field)),
            };
            put_bytes(&mut out, field.number, &changed);
        }
        Ok(out)
    }

    fn sql(&mut self, bytes: &[u8], local: &BTreeSet<String>) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        let query = required(&all, 1)?;
        let mut arguments = BTreeMap::new();
        for field in all.iter().filter(|field| matches!(field.number, 2 | 4)) {
            let entry = fields(field.bytes()?)?;
            let key = single(&entry, 1)?
                .map(|key| key.text())
                .transpose()?
                .unwrap_or_default();
            let Some(value) = single(&entry, 2)? else {
                continue;
            };
            let literal = if field.number == 2 {
                Some(value)
            } else {
                single(&fields(value.bytes()?)?, 1)?
            };
            if let Some(literal) = literal
                && let Some(text) = single(&fields(literal.bytes()?)?, 13)?
            {
                arguments.insert(key.to_owned(), text.text()?.to_owned());
            }
        }
        let changed = self.text(query, local, |parser, text| parser.query(text, &arguments))?;
        let mut out = Vec::new();
        for field in &all {
            match field.number {
                1 => put_bytes(&mut out, 1, changed.as_bytes()),
                2 | 3 => out.extend_from_slice(field.raw),
                4 => self.field(field, Holds::Message(Kind::NamedExpression), &mut out)?,
                5 => self.field(field, Holds::Message(Kind::Expression), &mut out)?,
                _ => return Err(unknown(field)),
            }
        }
        Ok(out)
    }

    fn expression_string(&mut self, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let all = fields(bytes)?;
        if let Some(other) = all.iter().find(|field| field.number != 1) {
            return Err(unknown(other));
        }
        let expression = required(&all, 1)?;
        text::no_variables(expression)?;
        if !text::may_read(expression) {
            return Ok(bytes.to_vec());
        }
        let changed = self.text(expression, &BTreeSet::new(), |parser, text| {
            parser.expression(text).map(Parsed::Query)
        })?;
        Ok(message(1, changed.as_bytes()))
    }

    /// `text` with the copy's names. The parser reads the result again, to prove that it reads what the plan says.
    fn text(
        &mut self,
        text: &str,
        local: &BTreeSet<String>,
        parse: impl Fn(&dyn SqlParser, &str) -> Result<Parsed, &'static str>,
    ) -> Result<String, Refusal> {
        text::no_variables(text)?;
        let query = |text: &str| match parse(self.parser, text).map_err(Refusal::new)? {
            Parsed::Query(reads) => Ok(reads),
            Parsed::Other => Err(Refusal::new(
                "it runs SQL that is not a query, which could change production",
            )),
        };
        let reads = query(text)?;
        let (edits, meanings) = text::edits(text, &reads, local, self.names, self.fraction)?;
        let changed = text::apply(text, edits)?;
        let again = query(&changed)?;
        text::check(&again, local, &meanings)?;
        self.meanings.extend(meanings);
        Ok(changed)
    }
}

fn unknown(field: &Field<'_>) -> Refusal {
    Refusal::new(format!(
        "its plan has a part that copies do not know (number {})",
        field.number
    ))
}

/// `relation` below the filter `rand(seed) < fraction`. A `Sample` is not allowed on a stream, a filter is.
fn sample(relation: &[u8], fraction: f64) -> Vec<u8> {
    let mut seed = Vec::new();
    // `Literal.integer`
    put_number(&mut seed, 6, u64::from(SAMPLE_SEED.unsigned_abs()));
    let mut part = Vec::new();
    // `Literal.double`
    put_double(&mut part, 11, fraction);
    let rand = function("rand", &[message(1, &seed)]);
    let mut filter = message(1, relation);
    put_bytes(&mut filter, 2, &function("<", &[rand, message(1, &part)]));
    message(4, &filter)
}

/// An `Expression` that calls a function.
fn function(name: &str, arguments: &[Vec<u8>]) -> Vec<u8> {
    let mut call = message(1, name.as_bytes());
    for argument in arguments {
        put_bytes(&mut call, 2, argument);
    }
    message(3, &call)
}
